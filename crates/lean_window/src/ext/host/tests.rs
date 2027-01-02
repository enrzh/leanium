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
    assert!(matches!(&h.take_orders(|_| true)[..], [Order::Scripts(_, scripts), Order::Start(x, url)] if scripts.is_empty() && x == X && url.ends_with("/_background")));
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
        self.h.take_orders(|_| true).into_iter().filter_map(|o| if let Order::Send(p, t) | Order::Inject(p, _, _, t) = o { Some((p, t)) } else { None }).collect()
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
    assert!(matches!(&s.h.take_orders(|_| true)[..], [Order::Popup { url, tab: 6, .. }] if url.ends_with("/p.html")));
    s.back(inject);
    let sent = s.sent();
    assert!(sent.len() == 2 && sent[0].1.starts_with("{\"worlds\"") && sent[1].1.contains("inject"), "{sent:?}");
}

#[test]
fn a_button_has_a_page_below_it_or_beside_the_tabs() {
    let mut s = set(&extension("panes", r#","side_panel":{"default_path":"side.html"},"icons":{"16":"a.png","48":"b.png"},"permissions":["sidePanel"]"#));
    let button = s.h.buttons().remove(0);
    assert_eq!((button.title.as_str(), button.icon.as_deref(), button.opens), ("panes", Some("b.png"), true));
    let own = |page: PageId, file: &str, is_beside| Pane { window: 1, page, extension: X.into(), url: format!("https://{X}.extension.invalid/{file}"), is_beside };
    s.h.set_panes(1, vec![own(70, "p.html", false), own(71, "side.html", true)]);
    let contexts = s.call("runtime.getContexts", "{}").1;
    assert!(contexts.contains("POPUP") && contexts.contains("SIDE_PANEL"), "{contexts}");
    // The popup closes itself, the page beside goes when it is turned off.
    s.say(70, &format!("https://{X}.extension.invalid/p.html"), r#"{"do":"call","n":1,"name":"tabs.remove","args":[-1]}"#);
    assert!(s.h.take_orders(|_| true).contains(&Order::Dismiss(70)));
    assert!(s.call("sidePanel.setOptions", r#"{"enabled":false}"#).0.contains(&Order::Dismiss(71)));
    assert!(s.call("sidePanel.open", r#"{"windowId":1}"#).1.contains("no page"));
    s.call("sidePanel.setOptions", r#"{"enabled":true}"#);
    // The button opens it if the extension wants that and has no popup, and closes it again.
    s.call("sidePanel.setPanelBehavior", r#"{"openPanelOnActionClick":true}"#);
    s.call("action.setPopup", r#"{"popup":""}"#);
    let click = Item { extension: X.into(), id: None, label: String::new() };
    s.h.choose(&click, 5, &Under::default(), s.now);
    assert!(s.h.take_orders(|_| true).contains(&Order::Dismiss(71)));
    s.h.set_panes(1, Vec::new());
    s.h.choose(&click, 5, &Under::default(), s.now);
    assert!(matches!(&s.h.take_orders(|_| true)[..], [Order::Panel { url, tab: None, .. }] if url.ends_with("/side.html")));
}

#[test]
fn a_button_says_something_else_for_a_tab() {
    let mut s = set(&extension("badges", r#","permissions":["tabs"]"#));
    s.call("action.setBadgeText", r#"{"text":"all"}"#);
    s.call("action.setBadgeText", r#"{"text":"6","tabId":6}"#);
    s.call("action.setTitle", r#"{"title":"Six","tabId":6}"#);
    assert_eq!((s.h.buttons()[0].badge.as_str(), s.h.buttons()[0].title.as_str()), ("all", "badges"));
    assert!(s.call("action.getBadgeText", r#"{"tabId":6}"#).1.contains(r#""value":"6""#));
    assert!(s.call("action.getBadgeText", "{}").1.contains(r#""value":"all""#));
    assert!(s.call("action.getTitle", r#"{"tabId":6}"#).1.contains("Six"));
    assert!(s.call("action.getPopup", "{}").1.contains("/p.html"));
    assert!(s.call("action.setBadgeText", r#"{"text":"x","tabId":77}"#).1.contains("No tab"));
    let tab = |id, url: &str, active| Tab { id, window: 1, pages: [id * 10, 0], url: url.into(), active, ..Tab::default() };
    s.h.set_tabs(1, true, vec![tab(5, "https://a.test/x", false), tab(6, "https://b.test/", true)], s.now);
    assert_eq!((s.h.buttons()[0].badge.as_str(), s.h.buttons()[0].title.as_str()), ("6", "Six"));
    // It was about the page that was there.
    s.h.set_tabs(1, true, vec![tab(5, "https://a.test/x", false), tab(6, "https://b.test/next", true)], s.now);
    assert_eq!((s.h.buttons()[0].badge.as_str(), s.h.buttons()[0].title.as_str()), ("all", "badges"));
}

#[test]
fn a_picture_of_a_page_needs_a_click_or_the_right_for_it() {
    let mut s = set(&extension("snap", ALL));
    // The site of a script is no right for a picture, and neither is "tabs".
    assert!(s.call("tabs.captureVisibleTab", "").1.contains("permission is required"));
    let click = Item { extension: X.into(), id: None, label: String::new() };
    s.h.choose(&click, 5, &Under::default(), s.now);
    s.h.take_orders(|_| true);
    let (orders, said) = s.call("tabs.captureVisibleTab", r#"1,{"format":"png"}"#);
    let [Order::Capture(snap)] = &orders[..] else { panic!("{orders:?}") };
    assert_eq!((snap.window, snap.tab, snap.url.as_str(), snap.quality, said.as_str()), (1, 5, "https://a.test/x", None, ""));
    let ask = snap.ask;
    assert!(s.call("tabs.captureVisibleTab", "").1.contains("quota"));
    // It comes in parts.
    s.h.captured(ask, Some("a".repeat(1_200_000)));
    let sent = s.sent();
    assert!(sent.len() == 3 && sent.iter().all(|(p, t)| *p == 99 && t.len() < MAX_TEXT) && sent[2].1.contains("result"));
    s.h.captured(ask, Some("again".into()));
    assert!(s.sent().is_empty());
    s.now += Duration::from_secs(1);
    assert!(s.call("tabs.captureVisibleTab", "7").1.contains("No window"));
    let ask = match &s.call("tabs.captureVisibleTab", "null").0[..] { [Order::Capture(snap)] => (snap.quality, snap.ask), all => panic!("{all:?}") };
    assert_eq!(ask.0, Some(92));
    s.h.captured(ask.1, None);
    assert!(s.sent()[0].1.contains("Failed to capture"));

    // Another tab in front is not lent; the right for a host is only for that.
    let tab = |id, page, url: &str, active| Tab { id, window: 1, pages: [page, 0], url: url.into(), active, ..Tab::default() };
    let mut s = set(&extension("snap-host", r#","host_permissions":["https://b.test/*"]"#));
    assert!(s.call("tabs.captureVisibleTab", "").1.contains("permission is required"));
    s.h.set_tabs(1, true, vec![tab(5, 50, "https://a.test/x", false), tab(6, 60, "https://b.test/", true)], s.now);
    s.h.take_orders(|_| true);
    assert!(matches!(&s.call("tabs.captureVisibleTab", "").0[..], [Order::Capture(snap)] if snap.tab == 6));
}

#[test]
fn a_picture_is_a_file_of_the_extension() {
    let of = |text: &str| panes::picture_of(&Json::parse(text).unwrap());
    assert_eq!(of(r#"{"16":"a.png","128":"c.png","48":"b.png"}"#).as_deref(), Some("b.png"));
    assert_eq!(of(r#"{"16":"a.png","19":"/d.png"}"#).as_deref(), Some("d.png"));
    assert_eq!(of("7"), None);
}

fn said(frame: u32, url: &str, words: &str) -> lean_shell::session::FrameSaid {
    let text = if words.is_empty() { String::new() } else { format!(r#"{{"x":"{X}",{}"#, &words[1..]) };
    lean_shell::session::FrameSaid { frame, url: url.into(), text, ..Default::default() }
}

#[test]
fn a_script_for_the_top_page_cannot_speak_in_a_frame() {
    let mut s = set(&extension("top-only", ALL));
    let url = "https://a.test/x";
    s.h.hear_in(50, &said(2, url, ""), s.now, 0.0);
    let call = r#"{"do":"call","n":1,"name":"storage.local.set","args":[{"key":1}]}"#;
    s.h.hear_in(50, &said(2, url, call), s.now, 0.0);
    assert!(s.h.states[X].areas[0].is_empty());
    s.page(call);
    assert!(s.h.states[X].areas[0].contains_key("key"));
}

#[test]
fn frames_have_numbers_and_rights_of_their_own() {
    let more = r#","permissions":["scripting","webNavigation"],"host_permissions":["https://a.test/*","https://f.test/*"],"content_scripts":[{"matches":["https://a.test/*","https://f.test/*"],"js":["b.js"],"all_frames":true}]"#;
    let mut s = set(&extension("frames", more));
    let now = s.now;
    for (frame, url) in [(2, "https://f.test/x"), (3, "https://other.test/")] {
        s.h.hear_in(50, &said(frame, url, ""), now, 1e12);
    }
    s.sent();
    // It is known who speaks.
    s.h.hear_in(50, &said(2, "https://f.test/x", r#"{"do":"call","n":1,"name":"runtime.sendMessage","args":[1]}"#), now, 1e12);
    let sent = s.sent();
    assert!(sent[0].1.contains(r#""frameId":2"#) && sent[0].1.contains("https://f.test/x"), "{sent:?}");
    // Not with the address of another document, and not where it was not let.
    s.h.hear_in(50, &said(2, "https://a.test/", r#"{"do":"call","n":1,"name":"runtime.sendMessage","args":[1]}"#), now, 1e12);
    s.h.hear_in(50, &said(3, "https://other.test/", r#"{"do":"call","n":1,"name":"runtime.sendMessage","args":[1]}"#), now, 1e12);
    assert!(s.sent().is_empty());
    s.back(r#"{"do":"call","n":2,"name":"webNavigation.getAllFrames","args":[{"tabId":5}]}"#);
    let sent = s.sent();
    assert!(sent[0].1.contains(r#""frameId":0"#) && sent[0].1.contains(r#""frameId":2"#) && !sent[0].1.contains("other.test"), "{sent:?}");
    // A message for one frame gets nowhere else.
    s.page(r#"{"do":"listen","name":"runtime.onMessage"}"#);
    s.h.hear_in(50, &said(2, "https://f.test/x", r#"{"do":"listen","name":"runtime.onMessage"}"#), now, 1e12);
    s.back(r#"{"do":"call","n":3,"name":"tabs.sendMessage","args":[5,"m",{"frameId":2}]}"#);
    assert_eq!(s.sent().iter().map(|m| m.0).collect::<Vec<_>>(), [at(50, 2)]);
    s.back(r#"{"do":"call","n":4,"name":"tabs.sendMessage","args":[5,"m",{"frameId":7}]}"#);
    assert!(s.sent()[0].1.contains("Receiving end does not exist"));
    // Scripts in all frames that it may see, with one answer for each.
    s.back(r#"{"do":"call","n":5,"name":"scripting.executeScript","args":[{"target":{"tabId":5,"allFrames":true},"code":"1","world":"MAIN"}]}"#);
    let sent = s.sent();
    assert_eq!(sent.iter().map(|m| m.0).collect::<Vec<_>>(), [50, at(50, 2)]);
    assert!(sent[0].1.contains(r#""main":true"#));
    let n = Json::parse(&sent[0].1).unwrap().get("n").unwrap().number().unwrap();
    assert_eq!(sent[1].1, lean_shell::session::World::for_frame("https://f.test/x", n as u64, X, &sent[0].1));
    let answer = format!(r#"{{"do":"answer","n":{n},"value":7}}"#);
    s.h.hear_in(50, &said(2, "https://f.test/x", &answer), now, 1e12);
    assert!(s.sent().is_empty());
    s.page(&answer);
    assert!(s.sent()[0].1.contains(r#"[{"frameId":0,"result":7},{"frameId":2,"result":7}]"#));
    s.back(r#"{"do":"call","n":6,"name":"scripting.executeScript","args":[{"target":{"tabId":5,"frameIds":[3]},"code":"1"}]}"#);
    assert!(s.sent()[0].1.contains("not allowed this site"));
    s.back(r#"{"do":"call","n":8,"name":"scripting.executeScript","args":[{"target":{"tabId":5,"frameIds":[2]},"code":"1"}]}"#);
    let sent = s.sent();
    let text = sent[0].1.lines().next().unwrap().to_owned();
    let mut refusal = lean_shell::session::FrameSaid { text, frame: 3, url: "https://other.test/".into(), ..Default::default() };
    s.h.hear_in(50, &refusal, now, 1e12);
    assert!(s.sent().is_empty());
    refusal.frame = 2;
    s.h.hear_in(50, &refusal, now, 1e12);
    assert!(s.sent()[0].1.contains("frame document changed"));
    // One that is removed takes along what is in it, and nothing else.
    let inner = lean_shell::session::FrameSaid { parent: 2, ..said(4, "https://f.test/in", "") };
    s.h.hear_in(50, &inner, now, 1e12);
    assert!(s.h.frames.contains_key(&at(50, 4)));
    s.h.hear_in(50, &lean_shell::session::FrameSaid { frame: 2, gone: true, ..Default::default() }, now, 1e12);
    assert_eq!(s.h.frames.keys().copied().collect::<Vec<_>>(), [at(50, 3)]);
    s.back(r#"{"do":"call","n":7,"name":"webNavigation.getAllFrames","args":[{"tabId":5}]}"#);
    let sent = s.sent();
    // The one that was asked and is gone has given its last answer, too.
    assert!(sent.len() == 2 && sent[1].1.contains(r#""frameId":0"#) && !sent[1].1.contains("f.test"), "{sent:?}");
    // With the page, all of them go.
    s.h.gone(50);
    assert!(s.h.frames.is_empty() && s.h.heeds.is_empty());
}

#[test]
fn scripts_can_be_added() {
    let mut s = set(&extension("added", r#","permissions":["scripting"],"host_permissions":["https://a.test/*"]"#));
    let call = |n: u32, name: &str, args: &str| format!(r#"{{"do":"call","n":{n},"name":"scripting.{name}","args":[{args}]}}"#);
    s.back(&call(1, "registerContentScripts", r#"[{"id":"one","matches":["https://a.test/*"],"js":["b.js"],"allFrames":true,"world":"MAIN","runAt":"document_start"}]"#));
    let orders = s.h.take_orders(|_| true);
    let Some(Order::Scripts(_, all)) = orders.iter().find(|o| matches!(o, Order::Scripts(..))) else { panic!("{orders:?}") };
    assert!(all.len() == 1 && all[0].main && all[0].frames);
    s.back(&call(2, "registerContentScripts", r#"[{"id":"one","matches":["https://a.test/*"],"js":["b.js"]}]"#));
    assert!(s.sent()[0].1.contains("Duplicate"));
    s.back(&call(3, "registerContentScripts", r#"[{"id":"two","matches":["https://a.test/*"],"js":["none.js"]}]"#));
    assert!(s.sent()[0].1.contains("Could not load"));
    s.back(&call(4, "getRegisteredContentScripts", ""));
    assert!(s.sent()[0].1.contains(r#""id":"one""#));
    s.back(&call(5, "unregisterContentScripts", r#"{"ids":["one"]}"#));
    assert!(s.h.take_orders(|_| true).contains(&Order::Scripts(X.to_owned(), Vec::new())));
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

#[test]
fn files_are_lent_to_the_sites_that_are_named() {
    let more = r#","sandbox":{"pages":["/box/*.html"]},"content_security_policy":{"extension_pages":"img-src 'none', script-src *","sandbox":"sandbox allow-scripts allow-same-origin"},
        "web_accessible_resources":[{"resources":["/b.js","img/*"],"matches":["https://a.test/x/*"]},{"resources":["p.html"],"matches":["<all_urls>"]}]"#;
    let e = extension("lent", more);
    let lends = |origin: &str, file: &str| e.lends(origin, &e.address(file));
    assert!(lends("https://a.test", "b.js") && lends("https://a.test", "img/a/b.png?x") && lends("https://c.test", "p.html#x"));
    assert!(!lends("https://b.test", "b.js") && !lends("https://a.test", "manifest.json") && !lends("null", "p.html"));
    let policy = e.answer("/b.js").unwrap().2.unwrap();
    assert!(policy.contains("frame-ancestors 'self'") && policy.matches(',').count() == 1, "{policy}");
    // One that keeps its origin is none.
    std::fs::create_dir_all(e.dir.join("box")).unwrap();
    std::fs::write(e.dir.join("box/a.html"), "x").unwrap();
    let policy = e.answer("/box/a.html").unwrap().2.unwrap();
    assert!(policy.starts_with("sandbox") && !policy.contains("same-origin"), "{policy}");
    assert!(e.is_boxed(&e.address("box/a.html?1")) && !e.is_boxed(&e.address("b.js")));
}

#[test]
fn more_rights_are_only_what_the_user_gives() {
    let e = extension("more", r#","permissions":["storage"],"optional_permissions":["tabs","nativeMessaging"],"optional_host_permissions":["https://*.b.test/*"]"#);
    let mut s = set(&e);
    let mine = format!("https://{X}.extension.invalid/p.html");
    let url = mine.clone();
    let tab = |active| Tab { id: 7, window: 1, pages: [70, 0], url: url.clone(), active, ..Tab::default() };
    s.h.set_tabs(1, true, vec![tab(true)], s.now);
    s.back(r#"{"do":"listen","name":"permissions.onAdded"}"#);
    s.back(r#"{"do":"listen","name":"permissions.onRemoved"}"#);
    s.sent();
    let ask = |s: &mut Set, what: &str, info: &str| {
        s.say(70, &mine, &format!(r#"{{"do":"call","n":1,"name":"permissions.{what}","args":[{info}]}}"#));
        let (asks, others): (Vec<Order>, Vec<Order>) = s.h.take_orders(|_| true).into_iter().partition(|o| matches!(o, Order::Ask { .. }));
        (asks, format!("{others:?}").replace('\\', ""))
    };
    // Not from the background, not what is not in the manifest, and not for more sites.
    s.back(r#"{"do":"call","n":1,"name":"permissions.request","args":[{"permissions":["tabs"]}]}"#);
    assert!(s.sent()[0].1.contains("user gesture"));
    for info in [r#"{"permissions":["scripting"]}"#, r#"{"origins":["https://c.test/*"]}"#, r#"{"origins":["<all_urls>"]}"#, r#"{"origins":["x"]}"#] {
        let (asks, said) = ask(&mut s, "request", info);
        assert!(asks.is_empty() && said.contains("error"), "{said}");
    }
    assert!(ask(&mut s, "request", r#"{"permissions":["nativeMessaging"]}"#).1.contains(r#""value":false"#));
    assert!(ask(&mut s, "request", r#"{"permissions":["storage"]}"#).1.contains(r#""value":true"#));
    let more = r#"{"permissions":["tabs"],"origins":["https://a.b.test/*"]}"#;
    assert!(ask(&mut s, "contains", more).1.contains(r#""value":false"#));
    let (asks, said) = ask(&mut s, "request", more);
    let [Order::Ask { page: 70, wants, ask: n, .. }] = &asks[..] else { panic!("{asks:?} {said}") };
    // One question at a time, and nothing is there before the answer.
    assert!(ask(&mut s, "request", more).1.contains("already"));
    assert!(!s.h.extensions[0].has("tabs") && !s.h.extensions[0].may_see("https://a.b.test/"));
    let mut given = (*e).clone();
    given.set_granted(wants);
    s.h.set_extensions(vec![Arc::new(given)], s.now, |_| None);
    s.h.answered(*n, true);
    let sent = s.sent();
    assert!(sent.iter().any(|(p, t)| *p == 99 && t.contains("onAdded") && t.contains("a.b.test")), "{sent:?}");
    assert!(sent.last().is_some_and(|(p, t)| *p == 70 && t.contains(r#""value":true"#)), "{sent:?}");
    assert!(ask(&mut s, "contains", more).1.contains(r#""value":true"#));
    assert!(s.h.extensions[0].may_see("https://a.b.test/") && !s.h.extensions[0].may_see("https://c.b.test/"));
    // It gives back what it was given, and nothing else.
    assert!(ask(&mut s, "remove", r#"{"permissions":["storage"]}"#).1.contains("required"));
    for saved in [false, true] {
        let said = ask(&mut s, "remove", r#"{"permissions":["tabs"]}"#).1;
        assert!(said.contains("Give(") && !said.contains("Send(") && s.h.extensions[0].has("tabs"), "{said}");
        let n = s.h.last;
        if saved {
            let mut changed = (*s.h.extensions[0]).clone();
            changed.set_granted(&["https://a.b.test/*".into()]);
            s.h.set_extensions(vec![Arc::new(changed)], s.now, |_| None);
            s.h.removed_rights(n, Ok(()));
            let sent = s.sent();
            assert!(sent.iter().any(|(p, t)| *p == 99 && t.contains("onRemoved")));
            assert!(sent.last().is_some_and(|(p, t)| *p == 70 && t.contains(r#""value":true"#)));
            assert!(!s.h.extensions[0].has("tabs"));
        } else {
            s.h.removed_rights(n, Err("read-only".into()));
            assert!(matches!(&s.sent()[..], [(70, error)] if error.contains("read-only")));
            assert!(s.h.extensions[0].has("tabs"));
        }
    }
}

#[test]
fn granting_active_tab_does_not_reuse_an_old_click() {
    let e = extension("old-click", r#","optional_permissions":["activeTab"]"#);
    let mut s = set(&e);
    let item = Item { extension: X.into(), id: None, label: String::new() };
    s.h.choose(&item, 5, &Under::default(), s.now);
    let mut granted = (*e).clone();
    granted.set_granted(&["activeTab".into()]);
    let granted = Arc::new(granted);
    s.h.set_extensions(vec![granted.clone()], s.now, |_| None);
    assert!(!s.h.is_lent(&granted, &s.h.tabs[0]));
    s.h.choose(&item, 5, &Under::default(), s.now);
    assert!(s.h.is_lent(&granted, &s.h.tabs[0]));
    s.h.set_extensions(vec![e], s.now, |_| None);
    s.h.set_extensions(vec![granted.clone()], s.now, |_| None);
    assert!(!s.h.is_lent(&granted, &s.h.tabs[0]));
}

#[test]
fn a_private_window_gives_no_rights() {
    let e = extension("none", r#","optional_permissions":["tabs"]"#);
    let now = Instant::now();
    let mut h = Host::new(true);
    h.set_extensions(vec![e], now, |_| Some("{}".into()));
    let mine = format!("https://{X}.extension.invalid/p.html");
    h.set_tabs(1, true, vec![Tab { id: 7, window: 1, pages: [70, 0], url: mine.clone(), active: true, ..Tab::default() }], now);
    h.hear(70, &mine, &format!(r#"{{"x":"{X}","do":"call","n":1,"name":"permissions.request","args":[{{"permissions":["tabs"]}}]}}"#), now, 0.0);
    let orders = format!("{:?}", h.take_orders(|_| true));
    assert!(orders.contains("private") && !orders.contains("Ask"), "{orders}");
}

impl Set {
    /// What comes of a call from the background.
    fn call(&mut self, name: &str, args: &str) -> (Vec<Order>, String) {
        self.back(&format!(r#"{{"do":"call","n":9,"name":"{name}","args":[{args}]}}"#));
        let (sent, others): (Vec<Order>, Vec<Order>) = self.h.take_orders(|_| true).into_iter().partition(|o| matches!(o, Order::Send(99, _)));
        (others, sent.into_iter().map(|o| if let Order::Send(_, t) = o { t } else { String::new() }).collect::<Vec<_>>().join("\n"))
    }
}

const SERVICES: &str = r#","permissions":["tabs","idle","notifications","offscreen","sidePanel","activeTab"],"side_panel":{"default_path":"side.html"},
    "commands":{"_execute_action":{"suggested_key":"Alt+Y"},"fill":{"suggested_key":"Alt+Shift+L","description":"Fills"}}"#;

#[test]
fn a_window_of_an_extension_is_a_tab() {
    let mut s = set(&extension("windows", SERVICES));
    let (orders, _) = s.call("windows.create", r#"{"url":"p.html?x","type":"popup"}"#);
    let [Order::Open { url, front: true, ask }] = &orders[..] else { panic!("{orders:?}") };
    let tab = |id, page, url: &str, active| Tab { id, window: 1, pages: [page, 0], url: url.into(), active, ..Tab::default() };
    s.h.set_tabs(1, true, vec![tab(5, 50, "https://a.test/x", false), tab(8, 80, url, true)], s.now);
    s.h.opened(*ask, Some(8), s.now);
    assert!(s.sent().iter().any(|(_, t)| t.contains(r#""id":1000000008"#) && t.contains("popup") && t.contains("tabs")));
    let (_, all) = s.call("windows.getAll", "{}");
    assert!(all.contains(r#""id":1,"#) && all.contains("1000000008"), "{all}");
    // The page of the user is still the one in front of his window.
    let (_, found) = s.call("tabs.query", r#"{"active":true,"currentWindow":true}"#);
    assert!(found.contains("a.test") && !found.contains("p.html"), "{found}");
    assert!(s.call("tabs.query", r#"{"windowId":1000000008}"#).1.contains("p.html"));
    assert!(s.call("runtime.getContexts", r#"{"contextTypes":["TAB"]}"#).1.contains("p.html"));
    // It closes its own, and not that of the user.
    assert!(s.call("windows.remove", "1").1.contains("error"));
    assert_eq!(s.call("windows.remove", "1000000008").0, [Order::Close(8)]);
}

#[test]
fn one_document_is_out_of_sight() {
    let mut s = set(&extension("beside", SERVICES));
    let page = format!("https://{X}.extension.invalid/off.html");
    assert!(s.call("offscreen.createDocument", r#"{"url":"https://a.test/"}"#).1.contains("error"));
    let (orders, said) = s.call("offscreen.createDocument", r#"{"url":"off.html"}"#);
    assert!(orders == [Order::StartBeside(X.into(), page.clone())] && said.is_empty());
    assert!(s.call("offscreen.createDocument", r#"{"url":"off.html"}"#).1.contains("single"));
    assert!(s.h.begun_beside(X, 77) && !s.h.begun_beside(X, 78));
    s.say(77, &page, r#"{"do":"listen","name":"runtime.onMessage"}"#);
    s.say(77, &page, r#"{"do":"ready"}"#);
    assert!(s.sent()[0].1.contains("value"));
    assert!(s.call("runtime.getContexts", r#"{"contextTypes":["OFFSCREEN_DOCUMENT"]}"#).1.contains("off.html"));
    // It hears messages as every page of the extension does.
    assert!(matches!(&s.call("runtime.sendMessage", "1").0[..], [Order::Send(77, _)]));
    assert_eq!(s.call("offscreen.closeDocument", "").0, [Order::End(77)]);
    assert!(s.call("offscreen.hasDocument", "").1.contains("false"));
    // One that does not come does not keep the extension waiting.
    s.call("offscreen.createDocument", r#"{"url":"off.html"}"#);
    s.now += BEGINS;
    s.back(r#"{"do":"none","n":1}"#);
    s.h.tick(s.now);
    assert!(s.sent().iter().any(|(_, t)| t.contains("did not come")));
}

#[test]
fn keys_notices_and_the_user() {
    use crate::ext::commands::Keys;
    let mut s = set(&extension("keys", SERVICES));
    s.back(r#"{"do":"listen","name":"commands.onCommand"}"#);
    let keys = |shift, key: &str| Keys { alt: true, shift, key: key.into(), ..Keys::default() };
    assert_eq!(s.h.command(&keys(false, "l")), None);
    let (id, name) = s.h.command(&keys(true, "l")).unwrap();
    s.h.run_command(&id, &name, 5, s.now);
    assert!(s.sent()[0].1.contains(r#""name":"commands.onCommand","args":["fill",{"id":5"#));
    // The keys lend the page, as a click does.
    assert!(s.h.is_lent(&s.h.extensions[0], &s.h.tabs[0]));
    let (id, name) = s.h.command(&keys(false, "y")).unwrap();
    s.h.run_command(&id, &name, 5, s.now);
    assert!(matches!(&s.h.take_orders(|_| true)[..], [Order::Popup { url, tab: 5, .. }] if url.ends_with("/p.html")));

    let (orders, said) = s.call("notifications.create", r#""a",{"type":"basic","title":"T","message":"M","iconUrl":"i"}"#);
    assert!(matches!(&orders[..], [Order::Notice(n)] if (n.extension.as_str(), n.name.as_str(), n.id.as_str(), n.title.as_str(), n.body.as_str()) == (X, "keys", "a", "T", "M")) && said.contains(r#""value":"a""#));
    assert!(matches!(&s.call("sidePanel.open", "{}").0[..], [Order::Panel { url, window: 1, tab: None, .. }] if url.ends_with("/side.html")));

    s.h.sense = Some(|| (100.0, false));
    assert!(s.call("idle.queryState", "60").1.contains("idle") && s.call("idle.queryState", "120").1.contains("active"));
    s.back(r#"{"do":"listen","name":"idle.onStateChanged"}"#);
    s.h.tick(s.now);
    assert!(s.sent()[0].1.contains(r#""args":["idle"]"#));
    s.h.sense = Some(|| (0.0, true));
    s.now += Duration::from_secs(15);
    assert!(s.h.wake_at().is_some_and(|at| at <= s.now));
    s.h.tick(s.now);
    assert!(s.sent()[0].1.contains(r#""args":["locked"]"#));
}

#[test]
fn nothing_works_that_was_not_allowed() {
    let mut s = set(&extension("bare", ""));
    for name in ["offscreen.createDocument", "notifications.create", "idle.queryState", "sidePanel.open", "scripting.executeScript", "alarms.create", "webNavigation.getAllFrames", "contextMenus.create", "storage.local.get"] {
        let (orders, said) = s.call(name, r#"{"url":"off.html","title":"t","id":"a","tabId":5}"#);
        assert!(orders.is_empty() && said.contains("error"), "{name}: {orders:?} {said}");
    }
}

#[test]
fn an_extension_says_who_has_its_storage() {
    let mut s = set(&extension("levels", ALL));
    s.page(r#"{"do":"listen","name":"storage.onChanged"}"#);
    s.call("storage.session.set", r#"{"key":"secret"}"#);
    s.page(r#"{"do":"call","n":1,"name":"storage.session.get","args":[]}"#);
    let sent = s.sent();
    assert!(sent.len() == 1 && sent[0].1.contains("not allowed"), "{sent:?}");
    // A script in a page cannot open it.
    let open = r#"{"accessLevel":"TRUSTED_AND_UNTRUSTED_CONTEXTS"}"#;
    s.page(&format!(r#"{{"do":"call","n":1,"name":"storage.session.setAccessLevel","args":[{open}]}}"#));
    assert!(s.sent()[0].1.contains("not allowed"));
    s.call("storage.session.setAccessLevel", open);
    s.page(r#"{"do":"call","n":1,"name":"storage.session.get","args":[]}"#);
    assert!(s.sent()[0].1.contains("secret"));
    s.call("storage.local.set", r#"{"k":1}"#);
    s.call("storage.local.setAccessLevel", r#"{"accessLevel":"TRUSTED_CONTEXTS"}"#);
    s.page(r#"{"do":"call","n":1,"name":"storage.local.get","args":[]}"#);
    assert!(s.sent().iter().any(|(p, t)| *p == 50 && t.contains("not allowed")));
    assert!(s.call("storage.local.setAccessLevel", r#"{"accessLevel":"all"}"#).1.contains("error"));
    assert!(s.call("storage.managed.get", r#"{"a":1}"#).1.contains(r#"{"a":1}"#) && s.call("storage.managed.set", r#"{"a":1}"#).1.contains("read-only"));
}

#[test]
fn style_sheets_have_the_texts() {
    let e = extension("css", r#","default_locale":"he""#);
    std::fs::write(e.dir.join("a.css"), "a { x: __MSG_@@bidi_start_edge__ __MSG_Name__ __MSG_none__ __MSG_b }").unwrap();
    let locale = e.dir.join("_locales/he");
    std::fs::create_dir_all(&locale).unwrap();
    std::fs::write(locale.join("messages.json"), r#"{"name":{"message":"N"}}"#).unwrap();
    let e = Extension::read(X.into(), &e.dir, &[]).unwrap();
    assert_eq!(e.answer("/a.css").unwrap().1, b"a { x: right N __MSG_none__ __MSG_b }");
}

#[test]
fn requests_are_seen_by_who_may_see_both_sides() {
    use lean_shell::blocker::{Sight, Step};
    let mut s = set(&extension("sees", r#","permissions":["webRequest"],"host_permissions":["https://a.test/*","https://c.test/*"]"#));
    assert!(!s.h.looks_at_requests());
    s.back(r#"{"do":"listen","name":"webRequest.onCompleted"}"#);
    s.back(r#"{"do":"listen","name":"webRequest.onBeforeRedirect"}"#);
    assert!(s.h.looks_at_requests());
    let sight = |by: &str, url: &str, step| Sight { number: 3, page: 50, by: by.into(), url: url.into(), kind: "xmlhttprequest", method: "POST".into(), step };
    let now = s.now;
    for (by, url) in [("https://a.test/x", "https://b.test/"), ("https://b.test/", "https://a.test/"), ("https://b.test/", "https://b.test/")] {
        s.h.saw(&sight(by, url, Step::Ends(200)), now, 0.0);
    }
    s.h.saw(&sight("https://a.test/x", "https://c.test/", Step::Begins), now, 0.0);
    s.h.saw(&sight("https://a.test/x", "https://c.test/", Step::Leads("https://b.test/private".into(), 302)), now, 0.0);
    assert!(s.sent().is_empty());
    s.h.saw(&sight("https://a.test/x", "https://c.test/", Step::Ends(201)), now, 0.0);
    let sent = s.sent();
    assert!(sent.len() == 1 && ["\"statusCode\":201", "\"tabId\":5", "\"requestId\":\"3\"", "\"initiator\":\"https://a.test\""].iter().all(|t| sent[0].1.contains(t)), "{sent:?}");
}

#[test]
fn rules_go_to_the_blocker_and_are_kept() {
    let more = r#","permissions":["declarativeNetRequest"],"declarative_net_request":{"rule_resources":[{"id":"one","enabled":true,"path":"one.json"},{"id":"two","enabled":false,"path":"two.json"}]}"#;
    let e = extension("rules", more);
    let mut h = Host::new(false);
    h.set_extensions(vec![e.clone()], Instant::now(), |_| Some("{}".into()));
    let first = h.take_orders(|o| matches!(o, Order::Rules { .. }));
    assert_eq!(first, [Order::Rules { extension: X.into(), files: vec!["one.json".into()], rules: Vec::new() }]);
    h.set_extensions(Vec::new(), Instant::now(), |_| None);
    assert!(h.take_orders(|_| true).contains(&Order::Rules { extension: X.into(), files: Vec::new(), rules: Vec::new() }));

    let mut s = Set { h: Host::new(false), now: Instant::now() };
    s.h.set_extensions(vec![e.clone()], s.now, |_| Some("{}".into()));
    s.h.begun(X, 99, s.now);
    s.back(r#"{"do":"ready"}"#);
    s.h.take_orders(|_| true);
    let (orders, _) = s.call("declarativeNetRequest.updateEnabledRulesets", r#"{"enableRulesetIds":["two"],"disableRulesetIds":["one"]}"#);
    assert!(matches!(&orders[..], [Order::Rules { files, .. }] if files == &["two.json"]));
    let rule = r#"{"id":4,"action":{"type":"block"},"condition":{"urlFilter":"||ads.test^"}}"#;
    let (orders, _) = s.call("declarativeNetRequest.updateDynamicRules", &format!(r#"{{"addRules":[{rule}]}}"#));
    assert!(matches!(&orders[..], [Order::Rules { rules, .. }] if rules.len() == 1));
    assert!(s.call("declarativeNetRequest.updateDynamicRules", &format!(r#"{{"addRules":[{rule}]}}"#)).1.contains("unique"));
    let (orders, said) = s.call("declarativeNetRequest.updateSessionRules", r#"{"addRules":[{"id":1,"action":{"type":"redirect"},"condition":{}}]}"#);
    assert!(orders.is_empty() && said.contains("not there"));
    // They are there again the next time.
    let kept = s.h.unwritten(s.now, true).swap_remove(0).1;
    let mut later = Host::new(false);
    later.set_extensions(vec![e], s.now, |_| Some(kept.clone()));
    assert!(later.take_orders(|_| true).iter().any(|o| matches!(o, Order::Rules { files, rules, .. } if files == &["two.json"] && rules.len() == 1)), "{kept}");
}

#[test]
fn a_server_is_told_a_name_by_who_may() {
    use lean_net::{Challenge, LoginFor};
    let hosts = r#""host_permissions":["https://a.test/*","https://c.test/*"]"#;
    let ask = |s: &mut Set, by: &str, url: &str, refused| {
        let (reply, came) = std::sync::mpsc::channel();
        let request = LoginFor { number: 4, page: 50, by: by.into(), kind: "image" };
        s.h.asks_login(LoginAsk { challenge: Challenge { request, url: url.into(), method: "GET".into(), realm: "r".into(), refused }, reply }, s.now, 0.0);
        (s.sent(), came)
    };
    // The right to look is not enough.
    let mut s = set(&extension("looks", &format!(r#","permissions":["webRequest"],{hosts}"#)));
    s.back(r#"{"do":"listen","name":"webRequest.onAuthRequired"}"#);
    let (sent, came) = ask(&mut s, "https://a.test/x", "https://c.test/p", 0);
    assert!(sent.is_empty() && came.recv().is_err());

    let mut s = set(&extension("knows", &format!(r#","permissions":["webRequest","webRequestAuthProvider"],{hosts}"#)));
    s.back(r#"{"do":"listen","name":"webRequest.onAuthRequired"}"#);
    // Neither for a site that it may not see, nor on one.
    for (by, url) in [("https://a.test/x", "https://b.test/"), ("https://b.test/", "https://a.test/")] {
        let (sent, came) = ask(&mut s, by, url, 0);
        assert!(sent.is_empty() && came.recv().is_err());
    }
    let (sent, came) = ask(&mut s, "https://a.test/x", "https://c.test:8443/p", 0);
    let m = Json::parse(&sent[0].1).unwrap();
    let n = m.get("n").and_then(Json::number).unwrap();
    let details = m.get("value").unwrap().write();
    for part in [r#""requestId":"4""#, r#""realm":"r""#, r#""isProxy":false"#, r#""challenger":{"host":"c.test","port":8443}"#, r#""tabId":5"#] {
        assert!(details.contains(part), "{details}");
    }
    // The page cannot answer, only the extension.
    let answer = format!(r#"{{"do":"login","n":{n},"value":{{"authCredentials":{{"username":"u","password":"p"}}}}}}"#);
    s.page(&answer);
    assert!(came.try_recv().is_err());
    s.back(&answer);
    assert_eq!(came.recv().unwrap(), ("u".to_owned(), "p".to_owned()));
    // It is not asked again, unless that was wrong.
    let (sent, came) = ask(&mut s, "", "https://c.test:8443/q", 0);
    assert!(sent.is_empty() && came.recv().is_ok());
    let (sent, came) = ask(&mut s, "", "https://c.test:8443/q", 1);
    let n = Json::parse(&sent[0].1).unwrap().get("n").and_then(Json::number).unwrap();
    s.back(&format!(r#"{{"do":"login","n":{n},"value":{{"cancel":true}}}}"#));
    assert!(came.recv().is_err());
    // Nobody waits for ever.
    let (sent, came) = ask(&mut s, "", "https://c.test/", 0);
    assert_eq!(sent.len(), 1);
    s.now += Duration::from_secs(21);
    s.h.tick(s.now);
    assert!(came.recv().is_err());

    // Permission may be withdrawn while the extension is answering.
    let (sent, came) = ask(&mut s, "", "https://c.test/", 0);
    let n = Json::parse(&sent[0].1).unwrap().get("n").and_then(Json::number).unwrap();
    let mut restricted = (*s.h.extensions[0]).clone();
    restricted.sites = Some(Vec::new());
    s.h.set_extensions(vec![Arc::new(restricted)], s.now, |_| None);
    s.back(&format!(r#"{{"do":"login","n":{n},"value":{{"authCredentials":{{"username":"u","password":"p"}}}}}}"#));
    assert!(came.try_recv().is_err());
}

#[test]
fn what_becomes_of_a_notification_is_told() {
    let mut s = set(&extension("notes", r#","permissions":["notifications"]"#));
    for name in ["onClicked", "onButtonClicked", "onClosed"] {
        s.back(&format!(r#"{{"do":"listen","name":"notifications.{name}"}}"#));
    }
    let make = |s: &mut Set, id: &str| s.call("notifications.create", &format!(r#""{id}",{{"title":"T","message":"M","requireInteraction":true,"buttons":[{{"title":"Yes"}},{{"title":"No"}},{{"title":"More"}}]}}"#));
    let (orders, _) = make(&mut s, "a");
    assert!(matches!(&orders[..], [Order::Notice(n)] if n.stays && n.buttons == ["Yes", "No"]), "{orders:?}");
    // Something is changed, and the rest stays.
    let (orders, said) = s.call("notifications.update", r#""a",{"message":"N"}"#);
    assert!(matches!(&orders[..], [Order::Notice(n)] if n.title == "T" && n.body == "N" && n.buttons.len() == 2) && said.contains(r#""value":true"#));
    assert!(s.call("notifications.update", r#""b",{}"#).1.contains(r#""value":false"#));
    assert!(s.call("notifications.getAll", "").1.contains(r#"{"a":true}"#));

    s.h.notice_said(X, "a", Said::Button(1), s.now);
    let sent = s.sent();
    assert!(sent.len() == 2 && sent[0].1.contains(r#""name":"notifications.onButtonClicked","args":["a",1]"#) && sent[1].1.contains(r#""name":"notifications.onClosed","args":["a",true]"#), "{sent:?}");
    // Only once.
    s.h.notice_said(X, "a", Said::Clicked, s.now);
    assert!(s.sent().is_empty() && !s.h.has_notice(X, "a"));
    make(&mut s, "c");
    s.h.notice_said(X, "c", Said::Clicked, s.now);
    assert!(s.sent()[0].1.contains(r#""name":"notifications.onClicked","args":["c"]"#));
    make(&mut s, "d");
    let said = s.call("notifications.clear", r#""d""#).1;
    assert!(said.contains(r#""value":true"#) && said.contains(r#""args":["d",false]"#), "{said}");
    for i in 0..20 {
        make(&mut s, &i.to_string());
    }
    assert!(!s.h.has_notice(X, "9") && s.h.has_notice(X, "10") && s.h.has_notice(X, "19"));
}

#[test]
fn scripts_that_were_added_are_there_the_next_time() {
    let e = extension("again", ALL);
    let mut s = set(&e);
    s.back(r#"{"do":"call","n":1,"name":"scripting.registerContentScripts","args":[[{"id":"one","matches":["https://a.test/*"],"js":["b.js"],"allFrames":true},{"id":"two","matches":["https://a.test/*"],"js":["b.js"],"persistAcrossSessions":false}]]}"#);
    s.sent();
    let kept = s.h.unwritten(s.now, true).swap_remove(0).1;
    let begin = |text: &str, e: &Arc<Extension>| {
        let mut h = Host::new(false);
        h.set_extensions(vec![e.clone()], s.now, |_| Some(text.to_owned()));
        let given = h.take_orders(|_| true).into_iter().find_map(|o| if let Order::Scripts(_, all) = o { Some(all) } else { None });
        (h.states[X].added.iter().map(|a| a.0.clone()).collect::<Vec<_>>(), given.map(|g| (g.len(), g.first().is_some_and(|s| s.frames))))
    };
    assert_eq!(begin(&kept, &e), (vec!["one".to_owned()], Some((1, true))));
    // Not for another version, nor without the right, nor if a file is not there any more.
    assert_eq!(begin(&kept.replace(r#""version":"1""#, r#""version":"0""#), &e), (vec![], Some((0, false))));
    assert_eq!(begin(&kept, &extension("noright", "")), (vec![], Some((0, false))));
    assert_eq!(begin(&kept.replace("b.js", "c.js"), &e), (vec![], Some((0, false))));
}

#[test]
fn injection_needs_the_displayed_document() {
    let e = extension("displayed", ALL);
    let mut s = set(&e);
    let tab = s.h.tabs[1].clone();
    s.h.lend(&e, &tab);
    s.h.tabs[1].pages = [0, 60];
    let call = r#"{"do":"call","n":1,"name":"scripting.executeScript","args":[{"target":{"tabId":6},"code":"1"}]}"#;
    s.back(call);
    assert!(matches!(&s.sent()[..], [(99, why)] if why.contains("not there yet")));
    s.h.tabs[1].pages = [60, 61];
    s.back(call);
    let orders = s.h.take_orders(|_| true);
    assert_eq!(orders.len(), 2);
    for order in orders {
        let Order::Inject(60, url, n, _) = order else { panic!() };
        assert_eq!(url, tab.url);
        s.h.injection_lost(n, 60);
    }
    assert!(matches!(&s.sent()[..], [(99, why)] if why.contains("document changed")));
}

#[test]
fn repeated_storage_keys_count_once_and_large_reads_fail() {
    let e = extension("duplicates", ALL);
    let mut s = set(&e);
    let area = &mut s.h.states.get_mut(X).unwrap().areas[0];
    for key in ["a", "b"] {
        area.insert(key.into(), (Json::Text("x".repeat(MAX_TEXT / 2)), MAX_TEXT / 2 + 3, 1));
    }
    let keys = Json::List(vec![text("a"); 1000]);
    let read = s.h.storage(&e, true, "local", "get", keys.clone(), s.now).unwrap();
    assert_eq!(read.members().len(), 1);
    assert_eq!(s.h.storage(&e, true, "local", "getBytesInUse", keys, s.now).unwrap(), Json::Number((MAX_TEXT / 2 + 3) as f64));
    assert!(s.h.storage(&e, true, "local", "get", Json::Null, s.now).is_err());
}

#[test]
fn repeated_files_and_localized_css_share_the_world_limit() {
    let e = extension("worldlimit", r#","content_scripts":[{"matches":["https://a.test/*"],"js":["b.js","b.js"],"css":["a.css"]}]"#);
    std::fs::write(e.dir.join("b.js"), "x".repeat(800)).unwrap();
    std::fs::write(e.dir.join("a.css"), "__MSG_@@extension_id__".repeat(30)).unwrap();
    let page = |room| e.for_page("https://a.test/", false, super::super::manifest::Place::Page, &[], room);
    assert!(page(4096).is_some());
    assert!(page(2500).is_none());
    std::fs::write(e.dir.join("a.css"), "__MSG_@@extension_id__".repeat(150)).unwrap();
    assert!(page(4096).is_none());
}

#[test]
fn first_post_waits_for_a_sleeping_background() {
    let mut s = set(&extension("firstpost", ALL));
    s.back(r#"{"do":"listen","name":"runtime.onConnect"}"#);
    s.now += IDLE;
    s.h.tick(s.now);
    s.sent();
    s.page(r#"{"do":"connect","port":"1:1"}"#);
    s.page(r#"{"do":"post","port":"1:1","value":7}"#);
    s.page(r#"{"do":"close","port":"1:1"}"#);
    assert!(matches!(&s.h.take_orders(|_| true)[..], [Order::Start(..)]));
    s.h.begun(X, 100, s.now);
    s.say(100, &format!("https://{X}.extension.invalid/_background"), r#"{"do":"ready"}"#);
    assert!(matches!(&s.sent()[..], [(100, a), (100, b), (100, c)] if c.contains("close") && a.contains("connect") && b.contains("post") && b.contains("\"value\":7")));
}

#[test]
fn undeliverable_messages_do_not_fill_pending_replies() {
    let e = extension("timeout", ALL);
    let mut s = set(&e);
    let from = (50, 1.0);
    assert!(s.h.message(&e, from, text("sender"), None, Json::Text("x".repeat(MAX_TEXT - 1)), s.now).is_err());
    assert!(s.h.asked.is_empty());
    s.h.states.get_mut(X).unwrap().back = Back::Asked(s.now);
    s.h.states.get_mut(X).unwrap().waits = vec![String::new(); MOST];
    assert!(s.h.message(&e, from, Json::Null, None, Json::Null, s.now).is_err());
    assert!(s.h.asked.is_empty());
    let state = s.h.states.get_mut(X).unwrap();
    state.back = Back::Awake(99, s.now);
    state.waits.clear();
    assert!(s.h.message(&e, from, text("sender"), None, Json::Null, s.now).is_ok());
    s.sent();
    s.h.tick(s.now + Duration::from_secs(61));
    assert!(s.h.asked.is_empty());
    assert!(s.sent().iter().any(|(page, t)| *page == 50 && t.contains("timed out")));
}

#[test]
fn own_panes_can_reach_the_window_gesture_check() {
    for is_beside in [false, true] {
        let mut s = set(&extension("panerights", r#","optional_permissions":["tabs"]"#));
        let url = format!("https://{X}.extension.invalid/p.html");
        s.h.set_panes(1, vec![Pane { window: 1, page: 70, extension: X.into(), url: url.clone(), is_beside }]);
        s.say(70, &url, r#"{"do":"call","n":1,"name":"permissions.request","args":[{"permissions":["tabs"]}]}"#);
        assert!(matches!(&s.h.take_orders(|_| true)[..], [Order::Ask { page: 70, .. }]));
    }
}

#[test]
fn empty_translations_still_charge_each_css_read() {
    let e = extension("empty-css", r#","default_locale":"en","content_scripts":[{"matches":["https://a.test/*"],"css":["a.css","a.css"]}]"#);
    let locale = e.dir.join("_locales/en");
    std::fs::create_dir_all(&locale).unwrap();
    std::fs::write(locale.join("messages.json"), r#"{"Empty":{"message":""}}"#).unwrap();
    let e = Extension::read(X.into(), &e.dir, &[]).unwrap();
    std::fs::write(e.dir.join("a.css"), "__MSG_eMPTY__".repeat(200)).unwrap();
    assert!(e.answer("/a.css").unwrap().1.is_empty());
    let page = |room| e.for_page("https://a.test/", false, super::super::manifest::Place::Page, &[], room);
    assert!(page(4096).is_none());
    assert!(page(8192).is_some());
}

#[test]
fn dynamic_and_session_rules_share_one_expansion_limit() {
    let e = extension("shared-filter", r#","permissions":["declarativeNetRequest"]"#);
    let mut s = set(&e);
    let domains = vec![r#""a.test""#; 900].join(",");
    let rule = format!(r#"{{"id":1,"action":{{"type":"block"}},"condition":{{"requestDomains":[{domains}],"initiatorDomains":[{domains}]}}}}"#);
    let add = format!(r#"{{"addRules":[{rule}]}}"#);
    let dynamic = "declarativeNetRequest.updateDynamicRules";
    assert!(matches!(&s.call(dynamic, &add).0[..], [Order::Rules { .. }]));
    let (orders, reply) = s.call("declarativeNetRequest.updateSessionRules", &add);
    assert!(orders.is_empty() && reply.contains("too long"));
    let more = add.replace(r#""id":1"#, r#""id":2"#);
    assert!(s.call(dynamic, &more).1.contains("too long"));
    let replace = more.replacen('{', r#"{"removeRuleIds":[1],"#, 1);
    assert!(matches!(&s.call(dynamic, &replace).0[..], [Order::Rules { rules, .. }] if rules.len() == 1));
}

#[test]
fn a_missing_manifest_script_does_not_strand_late_injections() {
    let e = extension("missing-world", r#","permissions":["scripting"],"host_permissions":["https://a.test/*"],"content_scripts":[{"matches":["https://a.test/*"],"js":["missing.js"]}]"#);
    assert!(e.is_for("https://a.test/x"));
    assert!(e.for_page("https://a.test/x", false, super::super::manifest::Place::Page, &[], MAX_TEXT).is_none());
    let mut s = set(&e);
    let args = r#"{"target":{"tabId":5},"code":"1","css":"p{}"}"#;
    let (orders, _) = s.call("scripting.executeScript", args);
    assert!(matches!(&orders[..], [Order::Inject(50, _, _, init), Order::Inject(50, ..)] if init.starts_with(r#"{"worlds":"#)));
    s.page(r#"{"do":"world"}"#);
    for name in ["scripting.insertCSS", "scripting.removeCSS"] {
        assert!(matches!(&s.call(name, args).0[..], [Order::Inject(50, ..)]));
    }
    s.h.hear_in(50, &said(2, "https://a.test/frame", ""), s.now, 1e12);
    let frame = r#"{"target":{"tabId":5,"frameIds":[2]},"code":"1"}"#;
    assert!(s.call("scripting.executeScript", frame).1.contains("not loaded"));
    assert_eq!(s.h.asked.len(), 3);
    s.h.tick(s.now + Duration::from_secs(61));
    assert!(s.h.asked.is_empty());
    assert_eq!(s.sent().iter().filter(|(_, t)| t.contains("timed out")).count(), 3);
}

#[test]
fn requests_wait_for_a_background_that_begins() {
    use lean_shell::blocker::{Sight, Step};
    for (rights, looks) in [(r#","permissions":["webRequest"],"host_permissions":["https://a.test/*"]"#, true), (r#","host_permissions":["https://a.test/*"]"#, false)] {
        let e = extension("begins", rights);
        let mut s = Set { h: Host::new(false), now: Instant::now() };
        let now = s.now;
        s.h.set_extensions(vec![e], now, |_| Some("{}".into()));
        assert_eq!(s.h.looks_at_requests(), looks);
        s.h.begun(X, 99, now);
        assert_eq!(s.h.looks_at_requests(), looks);
        let sight = Sight { number: 3, page: 50, by: String::new(), url: "https://a.test/".into(), kind: "document", method: "GET".into(), step: Step::Ends(200) };
        s.h.saw(&sight, now, 0.0);
        assert!(!s.sent().iter().any(|(_, t)| t.contains("onCompleted")), "not before it can hear");
        s.back(r#"{"do":"listen","name":"webRequest.onCompleted"}"#);
        s.back(r#"{"do":"ready"}"#);
        assert_eq!(s.sent().iter().any(|(p, t)| *p == 99 && t.contains("onCompleted")), looks);
    }
}
