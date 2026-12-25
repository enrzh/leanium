//! What is done one after the other in one task has one budget. The embedder
//! interrupts the task; what comes after the one that was interrupted waits for
//! the next task or frame, so that none is lost and none takes its time again.
#[macro_use]
mod common;
use std::ops::{Deref, DerefMut};
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::time::Duration;

use common::run;
use lean_dom::NodeId;
use lean_js::{
    AnimationEvent, AnimationEventKind, DomView, ElementLayout, FrameId, FrameInit, JsConfig, JsHost, JsRuntime, LogLevel,
    ModuleSource,
};

/// Says of each script that is about to hang that it does.
struct Host(Sender<()>);

impl JsHost for Host {
    no_trusted_types!();
    fn log(&mut self, _: LogLevel, message: &str) {
        if message == "hangs" {
            self.0.send(()).unwrap();
        }
    }
    fn observes_layout(&mut self) -> bool {
        true
    }
    fn element_layout(&mut self, _: &DomView, _: NodeId) -> Option<ElementLayout> {
        let bounds = [0.0, 0.0, 10.0, 10.0];
        Some(ElementLayout { bounds, border_size: [10.0; 2], content: bounds, vertical: false })
    }
}

const HTML: &str = "<!DOCTYPE html><head></head><body><div id=d></div><iframe></iframe></body>";

struct Page {
    js: JsRuntime,
    hangs: Receiver<()>,
}

impl Deref for Page {
    type Target = JsRuntime;
    fn deref(&self) -> &JsRuntime {
        &self.js
    }
}

impl DerefMut for Page {
    fn deref_mut(&mut self) -> &mut JsRuntime {
        &mut self.js
    }
}

/// A page with a frame. `wait(i)` does not return for the first `bad` numbers,
/// and notes the others in `ran`.
fn page(bad: usize) -> Page {
    let (hang, hangs) = channel();
    let host = || Box::new(Host(hang.clone()));
    let doc = || lean_dom::parse_html(HTML.as_bytes(), None);
    let mut js = JsRuntime::new(JsConfig::default(), host(), doc(), "https://example.com/").unwrap();
    let element = find(&js, "iframe");
    js.create_frame(FrameId::MAIN, element, FrameInit::new(host(), doc(), "https://example.com/in")).unwrap();
    run(&mut js, &format!("ran = []; d = document.getElementById('d'); wait = (i) => {{ if (i < {bad}) {{ console.log('hangs'); for (;;); }} ran.push(i) }}; 0"));
    Page { js, hangs }
}

fn find(js: &JsRuntime, tag: &str) -> NodeId {
    js.with_document(|d| d.descendants(d.root()).find(|&n| d.tag_name(n) == Some(tag))).unwrap()
}

/// Interrupts each script that hangs, 30 ms after it has begun to. What is only
/// slow, as on a busy machine, is left alone. Returns how many there were.
fn watched(page: &mut Page, f: impl FnOnce(&mut JsRuntime)) -> u32 {
    let Page { js, hangs } = page;
    let handle = js.interrupt_handle();
    let (done, ended) = channel::<()>();
    let count = std::thread::scope(|scope| {
        let watch = scope.spawn(move || {
            let mut count = 0;
            loop {
                if hangs.recv_timeout(Duration::from_millis(5)).is_ok() {
                    std::thread::sleep(Duration::from_millis(30));
                    handle.interrupt();
                    count += 1;
                } else if ended.try_recv() != Err(TryRecvError::Empty) {
                    return count;
                }
            }
        });
        // Dropped if `f` panics too, or the thread would never end.
        let done = done;
        f(js);
        drop(done);
        watch.join().unwrap()
    });
    js.clear_interrupt();
    count
}

/// What the embedder does in a turn: a frame, then tasks.
fn turn(js: &mut JsRuntime) {
    js.run_animation_frame();
    js.deliver_layout();
}

/// How things are begun: script, and what the embedder then does.
type Start = (&'static str, &'static str, fn(&mut JsRuntime, usize));

const STARTS: [Start; 9] = [
    ("frames", "for (let i = 0; i < n; i++) requestAnimationFrame(() => wait(i))", |_, _| ()),
    ("rejections", "onunhandledrejection = (e) => wait(e.reason); for (let i = 0; i < n; i++) Promise.reject(i)", |_, _| ()),
    ("observers", "for (let i = 0; i < n; i++) new MutationObserver(() => wait(i)).observe(d, { attributes: true }); d.id = 'x'", |_, _| ()),
    ("slots", "const h = document.createElement('div'), root = h.attachShadow({ mode: 'open' }); document.body.append(h); for (let i = 0; i < n; i++) { const s = document.createElement('slot'), x = document.createElement('i'); s.name = x.slot = i; s.onslotchange = () => wait(i); root.append(s); h.append(x) }", |_, _| ()),
    ("sizes", "for (let i = 0; i < n; i++) new ResizeObserver(() => wait(i)).observe(d)", |_, _| ()),
    ("sights", "for (let i = 0; i < n; i++) new IntersectionObserver(() => wait(i)).observe(d)", |_, _| ()),
    ("elements", "customElements.define('x-y', class extends HTMLElement { connectedCallback() { wait(+this.id) } })", |js, n| {
        js.run_parser(|doc| {
            let body = doc.descendants(doc.root()).find(|&x| doc.tag_name(x) == Some("body")).unwrap();
            for i in 0..n {
                let element = doc.create_element("x-y");
                doc.set_attr(element, "id", &i.to_string()).unwrap();
                doc.append_child(body, element).unwrap();
            }
        });
    }),
    ("modules", "for (let i = 0; i < n; i++) import(`/${i}`)", |js, _| {
        for module in js.take_module_requests() {
            let i = module.url.rsplit('/').next().unwrap();
            let source = ModuleSource { url: module.url.clone(), mime: "text/javascript".into(), text: format!("wait({i})") };
            js.complete_module(&module, Ok(source));
        }
    }),
    ("written scripts", "let text = ''; for (let i = 0; i < n; i++) text += `<script>parent.wait(${i})</script>`; const other = frames[0].document; other.open(); other.write(text); other.close()", |_, _| ()),
];

/// One callback that takes too long costs the others nothing but time.
#[test]
fn those_after_an_interrupt_run_later() {
    for (name, source, start) in STARTS {
        let mut js = page(1);
        let interrupts = watched(&mut js, |js| {
            let _ = js.eval(&format!("{{ const n = 6; {source} }}"), "");
            start(js, 6);
            for _ in 0..20 {
                turn(js);
                js.run_until_idle(Duration::from_secs(5));
            }
        });
        assert_eq!(interrupts, 1, "{name}");
        assert_eq!(run(&mut js, "ran.join()"), "1,2,3,4,5", "{name}");
        assert!(!js.wants_animation_frame() && js.pending(Duration::ZERO).tasks == 0, "{name}");
    }
}

/// However many callbacks there are that never return, no call of the embedder
/// takes much longer than one of them.
#[test]
fn many_that_do_not_return_take_no_longer_than_one() {
    for (name, source, start) in STARTS {
        let mut js = page(usize::MAX);
        let begun = watched(&mut js, |js| {
            let _ = js.eval(&format!("{{ const n = 300; {source} }}"), "");
        });
        assert!(begun <= 3, "{name}: {begun}");
        // Modules arrive one by one, each in a call of its own, which runs one.
        let calls = if name == "modules" { 300 } else { 3 };
        let begun = watched(&mut js, |js| start(js, 300));
        assert!(begun <= calls, "{name}: {begun}");
        for _ in 0..3 {
            let of_frame = watched(&mut js, |js| js.run_animation_frame());
            let of_layout = watched(&mut js, |js| js.deliver_layout());
            let of_tasks = watched(&mut js, |js| {
                js.run_until_idle(Duration::from_millis(20));
            });
            assert!(of_frame <= 3 && of_layout <= 3 && of_tasks <= 3, "{name}: {of_frame} {of_layout} {of_tasks}");
        }
        // It is an ordinary page still. Nobody watches now, so the callbacks
        // that are left have to return.
        assert_eq!(run(&mut js, "wait = () => 0; 1 + 1"), "2", "{name}");
    }
}

/// What waits can still be called off.
#[test]
fn what_waits_can_be_called_off() {
    let mut js = page(1);
    run(&mut js, "requestAnimationFrame(() => wait(0)); for (const i of [1, 2, 3]) globalThis['f' + i] = requestAnimationFrame(() => wait(i)); 0");
    watched(&mut js, |js| js.run_animation_frame());
    run(&mut js, "cancelAnimationFrame(f2); requestAnimationFrame(() => wait(4)); 0");
    js.run_animation_frame();
    assert_eq!(run(&mut js, "ran.join()"), "1,3,4");

    let mut js = page(1);
    run(&mut js, "onunhandledrejection = (e) => wait(e.reason); 0");
    watched(&mut js, |js| {
        js.eval("p = [0, 1, 2, 3].map((i) => Promise.reject(i)); 0", "").unwrap();
    });
    // In time, as nobody has been told of it.
    run(&mut js, "p[2].catch(() => 0); 0");
    js.run_until_idle(Duration::from_secs(1));
    assert_eq!(run(&mut js, "ran.join()"), "1,3");
}

/// A document that is interrupted in every frame does not keep the others from
/// their turn.
#[test]
fn each_document_has_its_turn() {
    for (looping, other) in [("window", "frames[0]"), ("frames[0]", "window")] {
        let mut js = page(1);
        run(&mut js, &format!("again = () => {{ {looping}.requestAnimationFrame(again); wait(0) }}; again2 = () => {{ {other}.requestAnimationFrame(again2); wait(1) }}; {looping}.requestAnimationFrame(again); {other}.requestAnimationFrame(again2); 0"));
        for _ in 0..6 {
            assert!(watched(&mut js, |js| js.run_animation_frame()) <= 2);
        }
        let ran: usize = run(&mut js, "ran.length").parse().unwrap();
        assert!(ran >= 5, "{looping}: {ran}");
    }
}

/// The events of animations wait for the next frame.
#[test]
fn events_of_animations_wait() {
    let mut js = page(1);
    run(&mut js, "d.addEventListener('animationend', (e) => wait(+e.animationName)); 0");
    let node = find(&js, "div");
    let event = |i: usize| AnimationEvent {
        kind: AnimationEventKind::AnimationEnd,
        animation: 0,
        node,
        pseudo: String::new(),
        name: i.to_string(),
        elapsed: 1.0,
    };
    let events: Vec<_> = (0..4).map(event).collect();
    let now = js.now();
    assert_eq!(watched(&mut js, |js| js.deliver_animations(now, &events)), 1);
    assert!(js.wants_animation_frame());
    js.deliver_animations(now + 16.0, &[event(4)]);
    assert_eq!(run(&mut js, "ran.join()"), "1,2,3,4");
    assert!(!js.wants_animation_frame());
}
