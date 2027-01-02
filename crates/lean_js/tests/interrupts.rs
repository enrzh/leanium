//! An interrupt can come between any two steps of script, those of the prelude
//! too. Whenever it does, the page goes on with nothing left at work, and what
//! its policy refuses is still refused.
mod common;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

use common::run;
use lean_js::TrustedTypes::{self, Free, Required};
use lean_js::{ContentCheck, ContentKind, FrameId, FrameInit, JsConfig, JsHost, JsLimits, JsRuntime, LogLevel, WorkerRequest};

/// What the documents of a page share.
#[derive(Default)]
struct World {
    /// What trusted types are required once a `<meta>` has come, or before.
    types: Cell<TrustedTypes>,
    by_meta: Cell<bool>,
    /// Source text that was about to be compiled without a policy of the page.
    compiled: RefCell<Vec<String>>,
}

struct Host(Rc<World>);

impl JsHost for Host {
    fn worker_trusted_types(&mut self, _: u32, _: &str) -> Option<TrustedTypes> {
        None
    }
    fn worker_types_violated(&mut self, _: u32, _: &str, _: &str) {}
    fn worker_allows_policy(&mut self, _: u32, name: &str, again: bool) -> bool {
        name != "bad" && !again
    }
    fn log(&mut self, _: LogLevel, _: &str) {}
    fn has_content_policy(&mut self) -> bool {
        self.0.types.get() != Free
    }
    fn meta_changed(&mut self, _: &lean_dom::Document) {
        if self.0.by_meta.get() {
            self.0.types.set(Required);
        }
    }
    fn allows(&mut self, check: &ContentCheck) -> bool {
        let source = matches!(check.kind, ContentKind::Eval | ContentKind::Script | ContentKind::InlineModule | ContentKind::ScriptUrl);
        if source && !check.text.trim().is_empty() {
            self.0.compiled.borrow_mut().push(format!("{:?} {:.80}", check.kind, check.text));
        }
        true
    }
    fn trusted_types(&mut self) -> TrustedTypes {
        self.0.types.get()
    }
    fn allows_trusted_policy(&mut self, name: &str, again: bool) -> bool {
        name != "bad" && !again
    }
    fn trusted_types_violated(&mut self, _: &str, _: &str) {}
    fn worker_script(&mut self, _: &WorkerRequest) -> Result<(), String> {
        Ok(())
    }
}

const HTML: &str = "<!DOCTYPE html><head></head><body><div id=d></div><div id=i>x<p>y</p></div><iframe></iframe></body>";

/// A page with a frame of its origin.
fn page(types: TrustedTypes, config: JsConfig) -> (JsRuntime, Rc<World>) {
    let world = Rc::new(World::default());
    world.types.set(types);
    let doc = lean_dom::parse_html(HTML.as_bytes(), None);
    let mut js = JsRuntime::new(config, Box::new(Host(world.clone())), doc, "https://example.com/").unwrap();
    let element = js.with_document(|d| d.descendants(d.root()).find(|&n| d.tag_name(n) == Some("iframe"))).unwrap();
    let init = FrameInit::new(Box::new(Host(world.clone())), lean_dom::parse_html(HTML.as_bytes(), None), "https://example.com/in");
    js.create_frame(FrameId::MAIN, element, init).unwrap();
    run(&mut js, "ran = 0; d = document.getElementById('d'); attempt = (f) => { try { f(); return 'ok' } catch (e) { return e.name } }; 0");
    (js, world)
}

/// Runs a script and stops it after so many microseconds. Without a hurry, a
/// thread that sleeps would do; here it has to be exact.
fn stopped_after(js: &mut JsRuntime, micros: u64, source: &str) -> String {
    let handle = js.interrupt_handle();
    let go = Arc::new(Barrier::new(2));
    let theirs = go.clone();
    let thread = std::thread::spawn(move || {
        theirs.wait();
        let at = Instant::now();
        let wait = Duration::from_micros(micros);
        if micros > 5000 {
            std::thread::sleep(wait);
        }
        while at.elapsed() < wait {
            std::hint::spin_loop();
        }
        handle.interrupt();
    });
    go.wait();
    let said = run(js, source);
    thread.join().unwrap();
    js.clear_interrupt();
    said
}

/// The sinks that let text through, of this document and of the frame.
fn open_sinks(js: &mut JsRuntime) -> String {
    // The page may have replaced everything.
    run(js, "(() => { let open = ''; const x = 'x'; for (let i = 0; i < 2; i++) { const w = i ? frames[0] : window; const { document } = w; const e = document.createElement('div'); const s = document.createElement('script'); const ways = { __proto__: null,
        html: () => { e.innerHTML = x }, eval: () => w.eval('1'), timer: () => w.setTimeout('1'), handler: () => e.setAttribute('onclick', x), text: () => { s.text = x; if (s.textContent !== x) throw 'half made: ' + Object.keys(s) }, inner: () => { s.innerText = x },
        src: () => { s.src = x }, write: () => document.write(x), parser: () => new w.DOMParser().parseFromString(x, 'text/html'), Function: () => new w.Function('1'), worker: () => new w.Worker(x) };
        for (const name in ways) { try { ways[name](); open += ' ' + name + i } catch (e) { if (typeof e === 'string') open += e } } } return open })()")
}

#[test]
fn nothing_is_left_at_work() {
    const HANG: &str = "stop = true; hang = () => { if (stop) for (;;); }; p = trustedTypes.createPolicy('p', { createHTML: (x) => x, createScript: (x) => x }); 0";
    for (name, before, hang, after, want) in [
        ("tree walker", "w = document.createTreeWalker(document, 1, () => { hang(); return 1 })", "w.nextNode()", "w.nextNode() !== null", "true"),
        ("node iterator", "w = document.createNodeIterator(document, 1, () => { hang(); return 1 })", "w.nextNode()", "w.nextNode() !== null", "true"),
        ("event", "e = new Event('x'); d.addEventListener('x', () => { n = 1; hang() })", "d.dispatchEvent(e)", "n = 0; d.dispatchEvent(e) + '' + n", "true1"),
        ("event state", "e = new Event('x'); d.addEventListener('x', hang)", "d.dispatchEvent(e)", "[e.eventPhase, e.currentTarget, window.event, e.composedPath().length].join()", "0,,,0"),
        ("event that stops", "e = new Event('x'); n = 0; d.addEventListener('x', (e) => { n++; e.stopImmediatePropagation(); hang() })", "d.dispatchEvent(e)", "[e.cancelBubble, d.dispatchEvent(e), n].join()", "false,true,2"),
        ("event to make again", "e = new Event('x'); d.addEventListener('x', hang)", "d.dispatchEvent(e)", "e.initEvent('y'); e.type", "y"),
        ("controller", "c = new TaskController(); c.signal.addEventListener('prioritychange', hang)", "c.setPriority('background')", "attempt(() => c.setPriority('user-blocking'))", "ok"),
        ("click", "n = 0; d.onclick = () => { n++; hang() }", "d.click()", "n = 0; d.click(); n", "1"),
        ("popover", "n = 0; d.popover = 'manual'; stop = false; d.showPopover(); stop = true; d.addEventListener('beforetoggle', () => { n++; hang() })", "d.hidePopover()", "n = 0; d.hidePopover(); n", "1"),
        ("request", "r = new Request('/x', { method: 'POST', body: 'b' }); savedHas = Headers.prototype.has", "Headers.prototype.has = hang; r.clone()", "Headers.prototype.has = savedHas; new Request(r); r.bodyUsed", "true"),
        ("observable", "s = null; n = 0; new Observable((x) => { s = x }).flatMap(() => { hang(); return [1] }).subscribe(() => n++)", "s.next(1)", "s.next(2); n", "1"),
        ("upgrade", "x = document.createElement('x-u'); document.body.append(x)", "customElements.define('x-u', class extends HTMLElement { constructor() { super(); hang(); this.y = 1 } })", "z = document.createElement('x-u'); z.y", "1"),
        ("reaction", "customElements.define('x-r', class extends HTMLElement { connectedCallback() { hang(); this.y = 1 } })", "f = document.createDocumentFragment(); f.append(document.createElement('x-r')); document.body.append(f)", "c = document.createElement('x-r'); document.body.append(c); c.y", "1"),
        ("interface", "customElements.define('x-i', class extends HTMLElement { constructor() { super(); hang() } }); t = document.createElement('template'); stop = false; t.innerHTML = p.createHTML('<video><x-i></x-i></video>'); stop = true", "v = document.importNode(t.content.firstChild, true)", "o = document.createElement('video'); [o instanceof HTMLVideoElement, typeof o.play, typeof HTMLVideoElement].join()", "true,function,function"),
        ("script after", "customElements.define('x-s', class extends HTMLElement { connectedCallback() { hang() } })", "f = document.createDocumentFragment(); s = document.createElement('script'); s.text = p.createScript('ran = 5'); f.append(document.createElement('x-s'), s); document.body.append(f)", "s = document.createElement('script'); s.text = p.createScript('ran = 7'); document.body.append(s); ran", "7"),
        ("policy", "q = trustedTypes.createPolicy('default', { createHTML(x) { hang(); return 'ok' }, createScript(x) { hang(); return null } })", "d.innerHTML = 'x'", "d.innerHTML = 'x'; d.innerHTML + attempt(() => eval('1'))", "okEvalError"),
        ("function", "N = new Proxy(function () {}, { get(t, k) { hang(); return t[k] } })", "Reflect.construct(Function, [p.createScript('ran = 1')], N)", "attempt(() => eval('ran = 1')) + ran", "EvalError0"),
        ("write", "0", "document.write(p.createHTML('<b id=w1></b><script>hang()</script><i id=w2></i>'))", "attempt(() => document.write('x')) + attempt(() => document.write(p.createHTML('<u id=w3></u>')))", "TypeErrorok"),
    ] {
        let (mut js, _) = page(Required, JsConfig::default());
        run(&mut js, HANG);
        let first = run(&mut js, &format!("{before}; 0"));
        assert_eq!(first, "0", "{name}");
        let said = stopped_after(&mut js, 60_000, hang);
        assert_eq!(said, "!script was interrupted", "{name}");
        assert_eq!(run(&mut js, &format!("stop = false; {after}")), want, "{name}");
        js.collect_garbage();
        assert_eq!(js.with_document(|d| d.held_count()), 0, "{name}");
        assert_eq!(open_sinks(&mut js).replace(" html0 write0 parser0", ""), "", "{name}");
    }
}

/// A heap fills in script that other script has called through the engine. All of
/// it ends, though only the innermost is told, and the next task is like any.
#[test]
fn a_heap_fills_in_a_nested_call() {
    for (name, before, call) in [
        ("listener", "d.addEventListener('x', fill); d.addEventListener('x', () => ran += 'second')", "d.dispatchEvent(new Event('x'))"),
        ("click", "d.onclick = fill; document.body.onclick = () => ran += 'second'", "d.click()"),
        ("listener in a listener", "d.addEventListener('y', fill); d.addEventListener('x', () => { try { d.dispatchEvent(new Event('y')) } finally { ran += 'inner' } })", "d.dispatchEvent(new Event('x'))"),
        ("node filter", "w = document.createTreeWalker(document, 1, () => { fill(); return 1 })", "w.nextNode()"),
        ("reaction", "customElements.define('x-n', class extends HTMLElement { connectedCallback() { fill() } })", "d.append(document.createElement('x-n'))"),
        ("upgrade", "customElements.define('x-m', class extends HTMLElement { constructor() { super(); fill() } })", "d.innerHTML = '<x-m></x-m><x-m></x-m>'"),
        ("default policy", "trustedTypes.createPolicy('default', { createScript(x) { fill(); return x } })", "document.createElement('script').text = 'x'"),
        ("written script", "0", "document.write('<script>fill()</script>')"),
        ("getter", "o = { get capture() { fill() } }", "d.addEventListener('z', () => {}, o)"),
        ("frame", "frames[0].document.body.onclick = fill", "frames[0].document.body.click()"),
        ("frame that calls back", "frames[0].fill = fill; frames[0].eval('call = () => { try { fill() } finally { parent.ran += \"inner\" } }')", "frames[0].call()"),
    ] {
        let types = if name == "default policy" { Required } else { Free };
        let (mut js, _) = page(types, JsConfig { max_old_space: Some(24 << 20), ..JsConfig::default() });
        run(&mut js, "stop = true; a = []; fill = () => { ran += 'full'; if (stop) for (;;) a.push(new Array(1e4).fill({})) }; 0");
        assert_eq!(run(&mut js, &format!("{before}; ran = ''; 0")), "0", "{name}");
        // Twice, as what is left of the first may only show then.
        for round in 0..2 {
            let said = run(&mut js, &format!("ran = ''; setTimeout(() => ran += 'timer'); try {{ {call} }} catch {{ ran += 'caught' }} finally {{ ran += 'finally' }} ran += 'after'; 0"));
            assert_eq!(said, "!script exceeded the heap limit", "{name} {round}");
            assert_eq!(run(&mut js, "a = []; ran"), "full", "{name} {round}");
            js.run_until_idle(Duration::from_secs(1));
            assert_eq!(run(&mut js, "ran"), "fulltimer", "{name} {round}");
            assert_eq!(run(&mut js, "ran = ''; e = new Event('n'); d.addEventListener('n', () => ran += e.eventPhase, { once: true }); d.dispatchEvent(e); ran + e.eventPhase + window.event"), "20undefined", "{name} {round}");
        }
        // The same call goes through once there is room.
        let said = run(&mut js, &format!("stop = false; ran = ''; try {{ {call} }} catch (e) {{ ran += 'caught ' + e }} finally {{ ran += 'finally' }} ran"));
        assert!(said.starts_with("full") && said.ends_with("finally") && !said.contains("caught"), "{name}: {said}");
    }
}

/// What a page does when the stack of an error is read, be it by itself or for a report.
#[test]
fn reading_a_stack_ends_as_well() {
    for endless in [
        "Error.prepareStackTrace = () => { for (;;); }; try { null.x } catch (e) { e.stack }",
        "class Own extends Error { get name() { for (;;); } } try { throw new Own('m') } catch (e) { e.stack }",
        "for (;;) { try { null.x } catch (e) { e.stack } }",
    ] {
        let (mut js, _) = page(Free, JsConfig::default());
        let handle = js.interrupt_handle();
        let thread = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            handle.interrupt();
        });
        let ended = js.eval(&format!("{endless}; for (;;);"), "a");
        thread.join().unwrap();
        assert!(ended.is_err(), "{endless}");
        js.clear_interrupt();
        assert_eq!(run(&mut js, "delete Error.prepareStackTrace; 'on'"), "on");
    }
}

/// The getters of a value that is stored.
#[test]
fn a_transaction_goes_on() {
    let (mut js, _) = page(Free, JsConfig::default());
    run(&mut js, "stop = true; seen = ''; r = indexedDB.open('x'); r.onupgradeneeded = () => r.result.createObjectStore('s'); r.onsuccess = () => { t = r.result.transaction('s', 'readwrite'); s = t.objectStore('s'); t.oncomplete = () => seen += 'end'; try { s.put({ get x() { try { s.put(1, 2) } catch (e) { seen += e.name } if (stop) for (;;); } }, 1) } finally { seen += 'no' } }; 0");
    let handle = js.interrupt_handle();
    let thread = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        handle.interrupt();
    });
    js.run_until_idle(Duration::from_secs(5));
    thread.join().unwrap();
    js.clear_interrupt();
    let said = run(&mut js, "stop = false; seen + '|' + attempt(() => s.put(2, 2))");
    // The task of the transaction is over, and so it is.
    assert!(said.starts_with("TransactionInactiveError"), "{said}");
    js.run_until_idle(Duration::from_secs(1));
    run(&mut js, "u = r.result.transaction('s', 'readwrite'); u.objectStore('s').put(3, 3).onsuccess = () => { seen += 'other' }; 0");
    js.run_until_idle(Duration::from_secs(1));
    let said = run(&mut js, "seen");
    assert!(said.ends_with("other") && !said.contains("no"), "{said}");
}

fn with_meta(config: JsConfig) -> (JsRuntime, Rc<World>) {
    let (mut js, world) = page(Free, config);
    world.by_meta.set(true);
    run(&mut js, "m = document.createElement('meta'); m.httpEquiv = 'Content-Security-Policy'; m.content = 'x'; 0");
    (js, world)
}

/// Trusted types come with a `<meta>`, and an interrupt with them.
#[test]
fn a_policy_counts_whenever_script_is_stopped() {
    let mut on = 0;
    for wait in (0..400).map(|n| n * 5) {
        let (mut js, world) = with_meta(JsConfig::default());
        stopped_after(&mut js, wait, "document.head.append(m); for (;;);");
        if world.types.get() == Required {
            on += 1;
            // Only the document with the element knows of it.
            let said = run(&mut js, "[attempt(() => { d.innerHTML = 'x' }), attempt(() => eval('1')), attempt(() => setTimeout('1')), attempt(() => document.write('x')), attempt(() => new DOMParser().parseFromString('x', 'text/html')), attempt(() => { document.createElement('script').innerText = 'x' })].join()");
            assert_eq!(said, "TypeError,EvalError,TypeError,TypeError,TypeError,TypeError", "after {wait}");
            // What it could not do then is made up for.
            let said = run(&mut js, "p = trustedTypes.createPolicy('p', { createScript: (x) => x }); Function(p.createScript('return 5'))()");
            assert_eq!(said, "5", "after {wait}");
        }
    }
    assert!(on > 200, "{on}");
}

/// The same with a heap that is full.
#[test]
fn a_policy_counts_whenever_the_heap_is_full() {
    let mut on = 0;
    let mut ended = 0;
    let config = JsConfig { max_old_space: Some(24 << 20), ..JsConfig::default() };
    let fill = |most: i32, small: i32| {
        let (mut js, world) = with_meta(config.clone());
        let said = run(&mut js, &format!("(() => {{ const all = []; for (let i = 0; i < {}; i++) all.push(new Array(1000).fill(i)); const small = []; for (let i = 0; i < {}; i++) small.push([i]); document.head.append(m); for (;;) all.push([1]) }})()", most, small));
        (js, world, said)
    };
    // How much fits so that the policy just gets in.
    let (mut fits, mut full) = (0, 4000);
    while full - fits > 1 {
        let most = (fits + full) / 2;
        if fill(most, 0).1.types.get() == Required { fits = most } else { full = most }
    }
    for less in 0..60 {
        let (mut js, world, said) = fill(fits + 4 - less / 4, less * 211);
        ended += i32::from(said.starts_with('!'));
        if world.types.get() == Required {
            on += 1;
            let said = run(&mut js, "[attempt(() => { d.innerHTML = 'x' }), attempt(() => eval('1')), attempt(() => setTimeout('1'))].join()");
            assert_eq!(said, "TypeError,EvalError,TypeError", "{less}");
        }
    }
    assert!(fits > 0 && on > 0 && ended == 60, "{fits} {on} {ended}");
}

/// The same as a frame gets its context, which is when script first looks.
#[test]
fn a_frame_is_as_strict_whenever_script_is_stopped() {
    for wait in (0..300).map(|n| n * 25) {
        let (mut js, _) = page(Required, JsConfig::default());
        stopped_after(&mut js, wait, "frames[0].document; for (;;);");
        // Without its first script, a frame may be none at all.
        assert!(matches!(&*open_sinks(&mut js), "" | "!Uncaught TypeError: no access"), "after {wait}");
    }
}

/// The page has no say in what is done after an interrupt.
#[test]
fn no_script_runs_after_an_interrupt() {
    for way in [
        "Object.defineProperty(window, 'event', { set() { sly() }, get() {}, configurable: true })",
        "it = Array.prototype[Symbol.iterator]; Array.prototype[Symbol.iterator] = function () { sly(); return it.call(this) }",
        "Set.prototype.clear = Map.prototype.clear = Set.prototype.has = sly",
        "d.addEventListener('x', { get handleEvent() { sly() } }); hold = () => d.dispatchEvent(new Event('x'))",
    ] {
        let (mut js, _) = page(Required, JsConfig::default());
        run(&mut js, &format!("slow = 0; armed = false; sly = () => {{ if (armed) slow++ }}; {way}; 0"));
        let said = stopped_after(&mut js, 60_000, "armed = true; for (;;);");
        assert_eq!(said, "!script was interrupted");
        assert_eq!(run(&mut js, "armed = false; slow"), "0", "{way}");
    }
}

/// The strings in a Rust source: those that are script are of use here, and
/// the others do not harm.
fn strings(source: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = source.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '/' if chars.peek() == Some(&'/') => while chars.next().is_some_and(|c| c != '\n') {},
            '\'' => {
                // A character, or a lifetime.
                if chars.peek() == Some(&'\\') {
                    chars.next();
                    chars.next();
                } else if chars.peek() == Some(&'"') {
                    chars.next();
                }
            }
            '"' => {
                let mut text = String::new();
                while let Some(c) = chars.next().filter(|&c| c != '"') {
                    match (c, chars.peek()) {
                        ('\\', Some('\n')) => while chars.peek().is_some_and(|c| c.is_whitespace()) { chars.next(); },
                        ('\\', Some('n')) => { chars.next(); text.push('\n') }
                        ('\\', Some(_)) => text.extend(chars.next()),
                        _ => text.push(c),
                    }
                }
                out.push(text.replace("{{", "{").replace("}}", "}"));
            }
            _ => {}
        }
    }
    out
}

/// What the tests of trusted types do, in any order and with interrupts at any
/// time.
#[test]
fn a_storm_of_what_trusted_types_refuse() {
    let mut all = strings(include_str!("trusted.rs"));
    all.retain(|s| s.contains(['=', '(']) && !s.contains("for (;;)"));
    assert!(all.len() > 300, "{}", all.len());
    let mut state = 7u64;
    let mut random = move |n: u64| {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (state >> 33) % n
    };
    let (mut stopped, mut checked) = (0, 0);
    for round in 0..150 {
        let (mut js, _) = page(Required, JsConfig::default());
        // What the tests have from their hosts.
        run(&mut js, "w = frames[0]; F = w; evil = 'x'; U = 'javascript:void(parent.ran = 1)'; T = { createHTML: String, createScript: String }; b = d; s = document.createElement('script'); 0");
        let mut done = Vec::new();
        for _ in 0..20 {
            let source = &all[random(all.len() as u64) as usize];
            done.push(source);
            // Most are over in a moment, so the time is one that a few take.
            let again = format!("for (let i = 0; i < 20; i++) {{ try {{ (0, () => {{ {source} }})() }} catch {{}} }}");
            let source = if random(3) == 0 { &again } else { source };
            stopped += i32::from(stopped_after(&mut js, random(400) * random(8), source).contains("interrupted"));
            let handle = js.interrupt_handle();
            handle.interrupt();
            js.run_until_idle(Duration::from_millis(5));
            js.clear_interrupt();
            js.take_resource_requests();
            js.take_mutations();
            js.take_module_requests();
        }
        // With a policy for everything, all may be open.
        let gone = run(&mut js, "String(trustedTypes.defaultPolicy ?? frames[0]?.trustedTypes.defaultPolicy ?? !frames[0])");
        if gone != "false" {
            continue;
        }
        checked += 1;
        assert_eq!(open_sinks(&mut js), "", "round {round}: {done:#?}");
        js.collect_garbage();
        assert_eq!(js.with_document(|d| d.held_count()), 0, "round {round}");
    }
    println!("stopped {stopped}, checked {checked}");
    assert!(stopped > 200 && checked > 40, "{stopped} {checked}");
}

/// Hostile calls of everything there is, with interrupts at any time.
#[test]
fn a_storm_of_hostile_calls() {
    let limits = JsLimits { canvas_pixels: 1 << 16, canvas_total_pixels: 1 << 20, canvases: 100, timers: 200, nodes: 200_000, ..Default::default() };
    let (mut js, world) = page(Required, JsConfig { limits, ..JsConfig::default() });
    let fuzz = include_str!("fuzz.js")
        .replace("switch (random(13)) {", "switch (random(15)) { case 13: other.adoptNode(any()); break; case 14: { const e = any(); other.adoptNode(e); document.adoptNode(e); break; }")
        .replace("let nested = 0;", "let nested = 0; const other = frames[0].document;")
        .replace("if (nested > 3) return;", "if (nested > 3) { if (random(40) === 0) nested = 0; return; }");
    assert!(fuzz.contains("case 14") && fuzz.contains("const other") && fuzz.contains("random(40)"));
    js.eval(&fuzz, "fuzz.js").unwrap();
    let mut stopped = 0;
    let first = world.compiled.borrow().len();
    for seed in 1..700u32 {
        let said = stopped_after(&mut js, 300 + u64::from(seed % 97) * 130, &format!("fuzz({seed}, 3000)"));
        stopped += i32::from(said.contains("interrupted"));
        js.run_until_idle(Duration::from_millis(5));
        js.take_resource_requests();
        js.take_mutations();
        js.take_module_requests();
        if seed % 50 == 0 {
            js.collect_garbage();
        }
        assert_eq!(world.compiled.borrow()[first..], [""; 0], "seed {seed}");
        assert_eq!(js.with_document(|d| d.held_count()), 0, "seed {seed}");
    }
    assert!(stopped > 300, "{stopped}");
    assert_eq!(run(&mut js, "String(window.ran)"), "0");
}
