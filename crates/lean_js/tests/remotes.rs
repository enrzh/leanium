//! Windows that live in another runtime.

#[macro_use]
mod common;
use std::cell::RefCell;
use std::rc::Rc;

use common::{check, run};
use lean_dom::NodeId;
use lean_js::{FrameId, JsConfig, JsHost, JsRuntime, LogLevel, NavigationRequest, WindowMessage};

#[derive(Default)]
struct Seen {
    messages: Vec<(FrameId, WindowMessage)>,
    navigations: Vec<String>,
}

#[derive(Clone, Default)]
struct Host(Rc<RefCell<Seen>>);

impl JsHost for Host {
    no_trusted_types!();
    fn log(&mut self, _: LogLevel, _: &str) {}
    fn post_to_remote(&mut self, frame: FrameId, message: WindowMessage) {
        self.0.borrow_mut().messages.push((frame, message));
    }
    fn navigate_remote(&mut self, frame: FrameId, request: &NavigationRequest) -> bool {
        let line = format!("{frame:?} {} {:?}", request.url, request.kind);
        self.0.borrow_mut().navigations.push(line);
        true
    }
}

fn runtime(html: &str, url: &str) -> (JsRuntime, Host) {
    let host = Host::default();
    let doc = lean_dom::parse_html(html.as_bytes(), None);
    let js = JsRuntime::new(JsConfig::default(), Box::new(host.clone()), doc, url);
    (js.expect("a runtime"), host)
}

fn iframes(js: &JsRuntime) -> Vec<NodeId> {
    js.with_document(|d| {
        let all = d.descendants(d.root());
        all.filter(|&n| d.tag_name(n) == Some("iframe")).collect()
    })
}

const SECOND: std::time::Duration = std::time::Duration::from_secs(1);

#[test]
fn a_window_elsewhere() {
    let (mut js, host) = runtime(
        "<!DOCTYPE html><body><iframe name=w></iframe><iframe></iframe>",
        "https://a.example/x",
    );
    let elements = iframes(&js);
    let id = js
        .create_remote_frame(FrameId::MAIN, elements[0])
        .expect("a stand-in");
    assert_eq!(js.remote_frame_of(FrameId::MAIN, elements[0]), Some(id));
    assert!(js.create_remote_frame(FrameId::MAIN, elements[0]).is_err());
    js.set_remote_length(id, 3);
    check(
        &mut js,
        &[
            ("var f = document.querySelector('iframe'), w = f.contentWindow; [w === f.contentWindow, w === frames[0], w === frames.w, length].join()", "true,true,true,1"),
            ("[w.closed, w.length, w.parent === window, w.top === window, w.opener, f.contentDocument].join()", "false,3,true,true,,"),
            ("['document', 'eval', 'x', 'name', '0'].map((k) => { try { return typeof w[k]; } catch (e) { return e.name; } }).join()", "SecurityError,SecurityError,SecurityError,SecurityError,SecurityError"),
            ("try { w.x = 1 } catch (e) { e.name }", "SecurityError"),
            ("try { w.location.href } catch (e) { e.name }", "SecurityError"),
            ("w.location = '/1'; w.location.href = '/2'; w.location.replace('/3'); w.location = 'javascript:alert(1)'; open('/4', 'w') === w", "true"),
            ("w.focus(); [document.activeElement === f, w.blur()].join()", "true,"),
            ("w.postMessage({ a: [1] }, 'https://b.example'); w.postMessage('own'); w.postMessage('any', '*'); 0", "0"),
        ],
    );
    let navigations = host.0.borrow().navigations.join("\n");
    let name = format!("{id:?}");
    assert_eq!(
        navigations.replace(&name, "w"),
        "w https://a.example/1 Push\nw https://a.example/2 Push\nw https://a.example/3 Replace\nw https://a.example/4 Push"
    );
    // The other side.
    let (mut other, back) = runtime("<!DOCTYPE html><body>", "https://b.example/");
    let (parent, top) = other.set_remote_parent(false);
    assert_eq!(parent, top);
    check(
        &mut other,
        &[
            ("[parent === window, parent === top, parent.parent === parent, frameElement].join()", "false,true,true,"),
            ("var got = []; onmessage = (e) => { got.push(JSON.stringify(e.data), e.origin, e.source === parent); e.source.postMessage('back', e.origin); }; 0", "0"),
        ],
    );
    let messages = std::mem::take(&mut host.0.borrow_mut().messages);
    let arrived: Vec<bool> = messages
        .into_iter()
        .map(|(_, m)| other.deliver_message(m, Some(parent)))
        .collect();
    assert_eq!(arrived, [true, false, true]);
    other.run_until_idle(SECOND);
    assert_eq!(
        run(&mut other, "got.join()"),
        "{\"a\":[1]},https://a.example,true,\"any\",https://a.example,true"
    );
    let answers = std::mem::take(&mut back.0.borrow_mut().messages);
    assert_eq!(answers.len(), 2);
    run(&mut js, "var heard = []; onmessage = (e) => heard.push(e.data, e.origin, e.source === w)");
    for (to, message) in answers {
        assert_eq!((to, message.origin()), (parent, "https://b.example"));
        assert!(js.deliver_message(message, Some(id)));
    }
    js.run_until_idle(SECOND);
    assert_eq!(
        run(&mut js, "heard.join()"),
        "back,https://b.example,true,back,https://b.example,true"
    );
    // Ends with its element, and for good when it is dropped.
    check(&mut js, &[("f.remove(); [w.closed, w.length, f.contentWindow].join()", "true,0,")]);
    assert!(js.drop_remote_frame(id));
    assert!(!js.drop_remote_frame(id));
    check(
        &mut js,
        &[("w.postMessage('late', '*'); w.location = '/x'; [w.closed, w.length, frames.length].join()", "true,0,0")],
    );
    assert!(host.0.borrow().messages.is_empty());
}

/// Messages with ports and buffers go over, also to another thread.
#[test]
fn ports_go_along() {
    let (mut js, host) = runtime("<iframe></iframe>", "https://a.example/");
    let element = iframes(&js)[0];
    js.create_remote_frame(FrameId::MAIN, element).expect("a stand-in");
    run(&mut js, "var c = new MessageChannel(), heard = []; c.port1.onmessage = (e) => heard.push(e.data); frames[0].postMessage(new Uint8Array([1, 2]).buffer, '*', [c.port2]); 0");
    let (_, message) = host.0.borrow_mut().messages.pop().expect("a message");
    std::thread::spawn(move || {
        let (mut other, _) = runtime("", "https://b.example/");
        run(&mut other, "onmessage = (e) => e.ports[0].postMessage(e.data.byteLength + ',' + e.source); 0");
        assert!(other.deliver_message(message, None));
        other.run_until_idle(SECOND);
    })
    .join()
    .expect("no panic");
    js.run_until_idle(SECOND);
    assert_eq!(run(&mut js, "heard.join()"), "2,null");
}

#[test]
fn who_may_navigate() {
    // A page below others may move the topmost only.
    let (mut js, host) = runtime("<body>", "https://b.example/");
    let (parent, top) = js.set_remote_parent(true);
    assert_ne!(parent, top);
    check(
        &mut js,
        &[
            ("[parent === top, parent.parent === top, top.top === top].join()", "false,true,true"),
            ("top.location = 'https://b.example/out'; try { parent.location = '/x' } catch (e) { e.name }", "SecurityError"),
        ],
    );
    assert_eq!(host.0.borrow().navigations.len(), 1);
}

/// What one costs, and that none is left over.
#[test]
fn stand_ins_are_small() {
    let page = format!("<body>{}", "<iframe></iframe>".repeat(200));
    let (mut js, _) = runtime(&page, "https://a.example/");
    let elements = iframes(&js);
    run(&mut js, "var all = []; document.querySelectorAll('iframe').forEach((f) => all.push(f)); all.length = 0; onmessage = 1; frames[0]; 0");
    js.collect_garbage();
    let before = js.memory_usage().heap_used;
    let ids: Vec<FrameId> = elements
        .iter()
        .map(|&e| js.create_remote_frame(FrameId::MAIN, e).expect("a stand-in"))
        .collect();
    js.collect_garbage();
    let bare = js.memory_usage().heap_used.saturating_sub(before) / 200;
    run(&mut js, "for (const f of document.querySelectorAll('iframe')) { all.push(f.contentWindow); f.contentWindow.postMessage(1, '*'); } 0");
    js.collect_garbage();
    let used = js.memory_usage().heap_used.saturating_sub(before) / 200;
    eprintln!("bytes for each stand-in: {bare} unused, {used} used");
    assert!(bare < 200 && used < 10_000);
    for id in ids {
        assert!(js.drop_remote_frame(id));
    }
    assert_eq!(run(&mut js, "all.every((w) => w.closed)"), "true");
}
