//! Workers, message ports and broadcast channels.

#[macro_use]
#[path = "common/free.rs"]
mod free;

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_js::{
    Activity, BlobMaker, BroadcastGroup, CodeCache, CodeCacheKey, FetchCredentials, FetchOptions,
    FetchRequest, FetchResponse, FetchWorker, JsConfig, JsError, JsHost, JsRuntime, LogLevel, MemoryPressure,
    Waker, WorkerRequest, WorkerScriptKind, WorkerSource,
};

const PAGE: &str = "https://example.com/dir/page.html";

#[derive(Default)]
struct Record {
    files: HashMap<String, String>,
    asked: Vec<WorkerRequest>,
    fetches: Vec<FetchRequest>,
    options: Vec<FetchOptions>,
    /// Headers of all answers.
    headers: Vec<(String, String)>,
    knows_origins: bool,
    /// Code caches, if they are kept.
    caches: Option<HashMap<CodeCacheKey, Arc<[u8]>>>,
    log: Vec<(LogLevel, String)>,
    errors: Vec<JsError>,
    group: Option<BroadcastGroup>,
    no_eval: bool,
    refuse: bool,
    woken: Arc<AtomicUsize>,
}

#[derive(Clone, Default)]
struct Host(Rc<RefCell<Record>>);

impl JsHost for Host {
    no_trusted_types!();
    fn worker_script(&mut self, request: &WorkerRequest) -> Result<(), String> {
        if self.0.borrow().refuse {
            return Err("not allowed".to_owned());
        }
        self.0.borrow_mut().asked.push(request.clone());
        Ok(())
    }
    fn fetch_with(&mut self, request: FetchRequest, options: FetchOptions) -> Result<(), String> {
        self.0.borrow_mut().fetches.push(request);
        self.0.borrow_mut().options.push(options);
        Ok(())
    }
    fn knows_worker_origins(&mut self) -> bool {
        self.0.borrow().knows_origins
    }
    fn keeps_code_cache(&mut self) -> bool {
        self.0.borrow().caches.is_some()
    }
    fn code_cache(&mut self, key: &CodeCacheKey) -> CodeCache {
        match self.0.borrow().caches.as_ref().and_then(|c| c.get(key)) {
            Some(bytes) => CodeCache::Bytes(bytes.clone()),
            None => CodeCache::Wanted,
        }
    }
    fn store_code_cache(&mut self, key: &CodeCacheKey, bytes: Vec<u8>) {
        let caches = &mut self.0.borrow_mut().caches;
        caches.as_mut().unwrap().insert(*key, bytes.into());
    }
    fn log(&mut self, level: LogLevel, message: &str) {
        self.0.borrow_mut().log.push((level, message.to_owned()));
    }
    fn uncaught(&mut self, error: &JsError) {
        self.0.borrow_mut().errors.push(error.clone());
    }
    fn waker(&mut self) -> Option<Waker> {
        let woken = self.0.borrow().woken.clone();
        Some(Arc::new(move || {
            woken.fetch_add(1, Ordering::Relaxed);
        }))
    }
    fn broadcast_group(&mut self) -> Option<BroadcastGroup> {
        self.0.borrow().group.clone()
    }
}

struct Page {
    js: JsRuntime,
    host: Host,
}

impl Page {
    fn with(config: JsConfig, files: &[(&str, &str)]) -> Page {
        let host = Host::default();
        for (name, text) in files {
            let url = format!("https://example.com/dir/{name}");
            host.0.borrow_mut().files.insert(url, (*text).to_owned());
        }
        let doc = lean_dom::parse_html(b"<p>", None);
        let js = JsRuntime::new(config, Box::new(host.clone()), doc, PAGE).unwrap();
        Page { js, host }
    }

    fn new(files: &[(&str, &str)]) -> Page {
        Page::with(JsConfig::default(), files)
    }

    fn run(&mut self, source: &str) -> String {
        match self.js.eval(source, "test.js") {
            Ok(v) => v.to_string(),
            Err(e) => format!("!{}", e.message),
        }
    }

    /// One turn of an embedder's loop.
    fn turn(&mut self) {
        let asked = std::mem::take(&mut self.host.0.borrow_mut().asked);
        for request in asked {
            if request.known {
                continue;
            }
            let (source, no_eval) = {
                let record = self.host.0.borrow();
                (record.files.get(&request.url).cloned(), record.no_eval)
            };
            let answer = source.map(|source| WorkerSource {
                mime: if request.url.ends_with(".json") { "text/json" } else { "" }.to_owned(),
                url: request.url,
                source,
                allow_eval: !no_eval,
            });
            self.js
                .complete_worker_script(request.id, answer.ok_or_else(|| "404".to_owned()));
        }
        let fetches = std::mem::take(&mut self.host.0.borrow_mut().fetches);
        for request in fetches {
            let response = FetchResponse {
                status: 200,
                body: request.url.clone().into_bytes(),
                url: request.url,
                headers: self.host.0.borrow().headers.clone(),
            };
            self.js.complete_fetch(request.id, Ok(response));
        }
        self.js.run_until_idle(Duration::from_millis(100));
        self.js.wait_for_messages(Duration::from_millis(2));
    }

    /// Goes on until an expression is true.
    fn until(&mut self, condition: &str) {
        let start = Instant::now();
        while self.run(condition) != "true" {
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "{condition}: seen = {}, errors {:?}, log {:?}",
                self.run("typeof seen === 'undefined' ? '' : JSON.stringify(seen)"),
                self.host.0.borrow().errors,
                self.host.0.borrow().log,
            );
            self.turn();
        }
    }

    /// Makes a worker `w` whose messages end up in `seen`.
    fn worker(&mut self, options: &str) {
        let made = self.run(&format!(
            "var seen = [], failed = []; var w = new Worker('w.js', {options}); \
             w.onmessage = (e) => seen.push(e.data); \
             w.onerror = (e) => {{ failed.push(e.message); e.preventDefault(); }}; typeof w"
        ));
        assert_eq!(made, "object");
    }
}

#[test]
fn messages_go_both_ways() {
    let mut page = Page::new(&[(
        "w.js",
        "postMessage('first'); onmessage = (e) => { postMessage([e.data.n + 1, e instanceof MessageEvent, e.isTrusted]); }; self.addEventListener('message', (e) => postMessage(name))",
    )]);
    page.worker("{ name: 'bob' }");
    // Sent before the script is there.
    page.run("w.postMessage({ n: 1 }); w.postMessage({ n: 2 })");
    page.until("seen.length === 5");
    assert_eq!(
        page.run("JSON.stringify(seen)"),
        r#"["first",[2,true,true],"bob",[3,true,true],"bob"]"#
    );
    assert!(page.host.0.borrow().errors.is_empty());
    // Once for each message, and the page is due then.
    assert!(page.host.0.borrow().woken.load(Ordering::Relaxed) >= 5);
    assert_eq!(page.js.next_timer_due(), None);
    page.run("w.postMessage({ n: 3 })");
    assert!(page.js.wait_for_messages(Duration::from_secs(10)));
    assert!(page.js.next_timer_due().is_some());
}

#[test]
fn builtin_text_in_workers() {
    let mut page = Page::new(&[("w.js", "postMessage(String(Event))")]);
    page.worker("{}");
    page.until("seen.length === 1");
    assert_eq!(page.run("seen[0]"), "function Event() { [native code] }");
}

#[test]
fn a_worker_has_no_document() {
    let mut page = Page::new(&[(
        "w.js",
        "const absent = ['window', 'document', 'HTMLElement', 'Node', 'Element', 'Document', 'localStorage', 'parent', 'top', 'frames', 'requestAnimationFrame', 'alert', 'getComputedStyle', 'DOMParser', 'XMLSerializer', 'MutationObserver', 'customElements', 'history', 'Window', 'Worker', 'SharedArrayBuffer', 'Image', 'CSS'].filter((n) => n in self);
         const present = ['self', 'postMessage', 'close', 'importScripts', 'fetch', 'setTimeout', 'crypto', 'URL', 'Blob', 'console', 'performance', 'WebAssembly', 'Intl', 'Promise', 'Array', 'Float64Array', 'navigator', 'location', 'addEventListener', 'dispatchEvent', 'BroadcastChannel', 'MessageChannel', 'structuredClone', 'XMLHttpRequest', 'queueMicrotask', 'Object', 'JSON', 'Math', 'Atomics', 'globalThis', 'undefined', 'NaN', 'parseInt', 'eval', 'FileReader', 'WeakRef', 'Date', 'TextDecoder', 'ReadableStream'].filter((n) => !(n in self));
         const odd = Object.getOwnPropertyNames(self).filter((n) => /^(HTML|SVG|CSS|Mutation|Element|screen|inner|outer|scroll)/.test(n));
         postMessage([absent.join(), present.join(), odd.join(), String(self), self === globalThis, self instanceof DedicatedWorkerGlobalScope, self instanceof EventTarget,
           location.href, location.origin, String(location), Object.prototype.toString.call(navigator), navigator.language, new Date().getFullYear() > 2000]);
         try { Reflect.construct(DedicatedWorkerGlobalScope, []) } catch (e) { postMessage(e.message) }
         const x = new XMLHttpRequest(); x.responseType = 'document'; postMessage(x.responseType);",
    )]);
    page.worker("{}");
    page.until("seen.length === 3");
    assert_eq!(
        page.run("JSON.stringify(seen)"),
        r#"[["","","","[object DedicatedWorkerGlobalScope]",true,true,true,"https://example.com/dir/w.js","https://example.com","https://example.com/dir/w.js","[object WorkerNavigator]","en-US",true],"Illegal constructor",""]"#
    );
    // The page keeps its own, and its document stays where it is.
    assert_eq!(
        page.run("[delete globalThis.document, typeof document, typeof HTMLElement].join()"),
        "false,object,function"
    );
}

#[test]
fn values_survive_the_way() {
    let mut page = Page::new(&[("w.js", "onmessage = (e) => postMessage(e.data)")]);
    page.worker("{}");
    page.run(
        "const buffer = new Uint8Array([1, 2, 3, 4]).buffer;
         const v = { s: 'gr\\u00fc\\u4e16', n: -0, big: 12345678901234567890n, d: new Date(5), r: /a+/gi, u: undefined, nan: NaN,
           m: new Map([[1, { deep: new Set([2]) }]]), a: [1, , 3], b: new Uint8Array(buffer, 1, 2), same: buffer, view: new DataView(buffer, 2),
           e: new RangeError('bad', { cause: 7 }), x: new DOMException('gone', 'AbortError'), blob: new Blob(['hello'], { type: 'a/b' }),
           file: new File(['f'], 'n.txt', { lastModified: 9 }), rect: new DOMRect(1, 2, 3, 4), box: Object('s'), boxed: Object(3n), image: new ImageData(1, 1) };
         v.self = v; Object.defineProperty(v, '__proto__', { value: 3, enumerable: true }); w.postMessage(v)",
    );
    page.until("seen.length === 1");
    page.run("var g = seen[0], text; g.blob.text().then((t) => text = t)");
    assert_eq!(
        page.run(
            "[g.s, Object.is(g.n, -0), g.big, g.d.getTime(), g.r, 'u' in g, g.nan, g.m.get(1).deep.has(2), 1 in g.a, g.a.length, [...g.b], g.b.buffer === g.same, g.view.getUint8(1),
              g.e instanceof RangeError, g.e.message, g.e.cause, g.x instanceof DOMException, g.x.name, g.x.code, text, g.blob.type, g.file instanceof File, g.file.name, g.file.lastModified,
              g.rect instanceof DOMRect, g.rect.right, typeof g.box, typeof g.boxed.valueOf(), g.image instanceof ImageData, g.image.data.length, g.self === g,
              Object.getOwnPropertyDescriptor(g, '__proto__').value, Object.getPrototypeOf(g) === Object.prototype].join('|')"
        ),
        "gr\u{fc}\u{4e16}|true|12345678901234567890|5|/a+/gi|true|NaN|true|false|3|2,3|true|4|true|bad|7|true|AbortError|20|hello|a/b|true|n.txt|9|true|4|object|bigint|true|4|true|3|true"
    );
}

#[test]
fn what_cannot_be_cloned_is_refused() {
    let mut page = Page::new(&[("w.js", "")]);
    page.worker("{}");
    let bad = "[() => 1, Symbol('x'), document, document.body, new Event('x'), Promise.resolve(), new WeakMap(), new WeakRef({}), new Proxy({}, {}), new URL('a:b'), new Headers(), window, navigator, location, new MessageChannel().port1, (function* () {})(), [1].values && new Map().entries(), new AbortController().signal, Object.create(Event.prototype)]";
    assert_eq!(
        page.run(&format!(
            "const bad = {bad}; const names = new Set(); let n = 0;
             for (const f of [structuredClone, (v) => w.postMessage(v), (v) => new MessageChannel().port1.postMessage(v), (v) => window.postMessage(v), (v) => new BroadcastChannel('c').postMessage(v)])
               for (const v of bad) for (const x of [v, {{ x: [v] }}]) try {{ f(x); names.add('passed ' + String(v)) }} catch (e) {{ names.add(e.name); n++ }}
             [[...names].join(), n === bad.length * 10].join()"
        )),
        "DataCloneError,true"
    );
    // The page is not misled by objects that pretend to be something else.
    assert_eq!(
        page.run("[Object.create(Map.prototype), Object.create(Array.prototype), { [Symbol.toStringTag]: 'Date' }].map((v) => Object.getPrototypeOf(structuredClone(v)) === Object.prototype).join()"),
        "true,true,true"
    );
}

#[test]
fn buffers_are_transferred() {
    let mut page = Page::new(&[(
        "w.js",
        "onmessage = ({ data }) => { const b = data.buffer ?? data; new Uint8Array(b)[0]++; postMessage(data, [b]); postMessage(b.byteLength) }",
    )]);
    page.worker("{}");
    assert_eq!(
        page.run("const b = new ArrayBuffer(1 << 20); w.postMessage(b, [b]); const v = new Float64Array([1, 2]); w.postMessage(v, { transfer: [v.buffer] }); [b.byteLength, b.detached, v.length].join()"),
        "0,true,0"
    );
    page.until("seen.length === 4");
    assert_eq!(
        page.run("[seen[0].byteLength, new Uint8Array(seen[0])[0], seen[1], seen[2].length, seen[2][1], seen[3]].join()"),
        "1048576,1,0,2,2,0"
    );
    // Nothing is taken if the message does not go off.
    assert_eq!(
        page.run(
            "const c = new ArrayBuffer(8), names = [];
             for (const [m, t] of [[() => 1, [c]], [1, [c, c]], [1, [b]], [1, [{}]], [1, [c, 1]], [b, []], [v, []]]) for (const f of [(m, t) => w.postMessage(m, t), (m, t) => structuredClone(m, { transfer: t })])
               try { f(m, t); names.push('passed') } catch (e) { names.push(e.name) }
             [new Set(names).size, names[0], names.length, c.byteLength].join()"
        ),
        "1,DataCloneError,14,8"
    );
    assert_eq!(
        page.run("const d = structuredClone({ c, again: new Uint8Array(c, 4) }, { transfer: [c] }); [c.byteLength, d.c.byteLength, d.again.buffer === d.c, d.again.length].join()"),
        "0,8,true,4"
    );
    assert_eq!(
        page.run("const m = new WebAssembly.Memory({ initial: 1 }); try { w.postMessage(1, [m.buffer]) } catch (e) { e.name + m.buffer.byteLength }"),
        "DataCloneError65536"
    );
}

#[test]
fn ports_travel() {
    let mut page = Page::new(&[(
        "w.js",
        "onmessage = (e) => { const [port] = e.ports; port.onmessage = (m) => { port.postMessage([m.data, e.data.port === port]); if (m.data === 'back') postMessage('returned', [port]); } }",
    )]);
    page.worker("{}");
    page.run(
        "var got = [], back; const { port1, port2 } = new MessageChannel(); port1.onmessage = (e) => got.push(e.data);
         port1.postMessage('early'); w.postMessage({ port: port2 }, [port2]); port1.postMessage('late');",
    );
    page.until("got.length === 2");
    assert_eq!(
        page.run("JSON.stringify(got)"),
        r#"[["early",true],["late",true]]"#
    );
    // And home again, to be used here.
    page.run("w.onmessage = (e) => { back = e.ports[0]; back.onmessage = (e) => got.push('home ' + e.data); }; port1.postMessage('back')");
    page.until("back !== undefined");
    page.run("port1.postMessage('hi'); back.postMessage('ho')");
    page.until("got.length === 5");
    assert_eq!(
        page.run("[got[3], got[4], port2 instanceof MessagePort].join()"),
        "home hi,ho,true"
    );
    // One that is gone no longer does anything, and neither does its message.
    assert_eq!(
        page.run("port2.postMessage(1); port2.start(); port2.close(); try { w.postMessage(1, [port2]) } catch (e) { e.name }"),
        "DataCloneError"
    );
    // The other end hears when it is closed.
    page.run("var ended = 0; port1.onclose = () => ended++; back.close()");
    page.until("ended === 1");
}

#[test]
fn ports_within_the_page() {
    let mut page = Page::new(&[]);
    page.run(
        "var log = []; const c = new MessageChannel(), d = new MessageChannel();
         c.port1.postMessage(1); c.port2.addEventListener('message', (e) => log.push(e.data)); 0",
    );
    page.js.run_until_idle(Duration::from_secs(1));
    // A listener alone does not start a port.
    assert_eq!(page.run("log.join()"), "");
    page.run("c.port2.start(); c.port1.postMessage(2); d.port1.postMessage('waits'); c.port1.postMessage('take', [d.port2]); c.port2.addEventListener('message', (e) => { if (e.ports[0]) e.ports[0].onmessage = (e) => log.push(e.data) })");
    page.js.run_until_idle(Duration::from_secs(1));
    assert_eq!(page.run("log.join()"), "1,2,take,waits");
    page.run("c.port2.onclose = () => log.push('closed'); c.port1.postMessage('last'); c.port1.close(); c.port2.postMessage('nobody')");
    page.js.run_until_idle(Duration::from_secs(1));
    assert_eq!(page.run("log.slice(4).join()"), "last,closed");
    assert_eq!(
        page.run("try { c.port2.postMessage(1, [c.port2]) } catch (e) { e.name }"),
        "DataCloneError"
    );
    page.run("onmessage = (e) => log.push(e.ports.length + e.origin + (e.source === window)); window.postMessage(1, '*', [new MessageChannel().port1]); window.postMessage(1, { transfer: [] })");
    page.js.run_until_idle(Duration::from_secs(1));
    assert_eq!(
        page.run("log.slice(6).join()"),
        "1https://example.comtrue,0https://example.comtrue"
    );
}

#[test]
fn import_scripts() {
    let mut page = Page::new(&[
        ("w.js", "importScripts('a.js', '/dir/b.js'); postMessage(a + b); try { importScripts('none.js') } catch (e) { postMessage(e.name) } try { importScripts('bad.js') } catch (e) { postMessage(e.name) } try { importScripts('http://[') } catch (e) { postMessage(e.name) } onmessage = () => { importScripts('a.js'); postMessage('later') }; importScripts(URL.createObjectURL(new Blob(['postMessage(7)'])))"),
        ("a.js", "var a = 1"),
        ("b.js", "var b = a + 1"),
        ("bad.js", "throw new RangeError()"),
    ]);
    page.worker("{}");
    page.run("w.postMessage(0)");
    page.until("seen.length === 6");
    assert_eq!(
        page.run("seen.join()"),
        "3,NetworkError,RangeError,SyntaxError,7,later"
    );
}

#[test]
fn module_workers() {
    let mut page = Page::new(&[
        ("w.js", "import { x } from './x.js'; let type; try { importScripts('x.js') } catch (e) { type = e.name } onmessage = async (e) => { const m = await import('./y.js'); postMessage([x, m.y, e.data, type, this === undefined, import.meta.url]) }"),
        ("x.js", "export { z as x } from './z.js'"),
        ("z.js", "export const z = 5"),
        ("y.js", "export const y = 6"),
    ]);
    page.worker("{ type: 'module' }");
    page.run("w.postMessage('early')");
    page.until("seen.length === 1");
    assert_eq!(
        page.run("seen.join()"),
        "5,6,early,TypeError,true,https://example.com/dir/w.js"
    );
    // One whose import is missing.
    page.host.0.borrow_mut().files.insert(
        "https://example.com/dir/w.js".to_owned(),
        "import './none.js'".to_owned(),
    );
    page.worker("{ type: 'module' }");
    page.until("failed.length === 1");
}

#[test]
fn modules_that_are_data() {
    let mut page = Page::new(&[
        ("w.js", "import a from './a.json' with { type: 'json' }; const all = [a.b]; for (const [u, type] of [['./no.txt', 'json'], ['./a.json', 'css'], [URL.createObjectURL(new Blob(['[7]'], { type: 'application/json' })), 'json']]) await import(u, { with: { type } }).then((m) => all.push(m.default[0]), (e) => all.push(e.name)); postMessage(all.join())"),
        ("a.json", "{\"b\":5}"),
        ("no.txt", "[1]"),
    ]);
    page.worker("{ type: 'module' }");
    page.until("seen.length === 1");
    assert_eq!(page.run("seen.join()"), "5,TypeError,TypeError,7");
}

#[test]
fn errors_reach_the_page() {
    let mut page = Page::new(&[
        ("w.js", "onmessage = (e) => { if (e.data === 1) throw new Error('one'); if (e.data === 2) Promise.reject(new Error('two')); if (e.data === 3) { onerror = (...a) => { postMessage(a.length); return true }; throw 3 } }; throw new Error('start')"),
        ("syntax.js", "let let"),
    ]);
    page.run("var seen = [], errors = []; const w = new Worker('w.js'); w.onmessage = (e) => seen.push(e.data); w.onerror = (e) => { errors.push(e.message + e.filename.slice(-4) + e.lineno); return false }");
    page.run("w.postMessage(1); w.postMessage(2); w.postMessage(3)");
    page.until("seen.length === 1");
    assert_eq!(page.run("seen[0]"), "5");
    assert_eq!(
        page.run("errors.map((e) => e.replace('Uncaught ', '')).join()"),
        "Error: startw.js1,Error: onew.js1,(in promise) Error: twow.js1"
    );
    assert!(page.host.0.borrow().errors.is_empty());
    // If nobody cares, the host hears of it.
    page.run("var n = 0; for (const f of ['syntax.js', 'none.js']) new Worker(f).addEventListener('error', () => n++)");
    page.until("n === 2");
    let errors = std::mem::take(&mut page.host.0.borrow_mut().errors);
    assert_eq!(errors.len(), 2, "{errors:?}");
    // Refusals of the host, and what the constructor itself refuses.
    page.host.0.borrow_mut().refuse = true;
    page.run("const r = new Worker('w.js'); r.onerror = (e) => { seen.push(e.message) }; r.postMessage(1); r.terminate()");
    page.until("seen.length === 2");
    assert_eq!(page.run("seen[1]"), "not allowed");
    assert_eq!(
        page.run("[() => new Worker(), () => new Worker('http://['), () => new Worker('https://other.com/w.js'), () => new Worker('w.js', { type: 'x' }), () => Worker('w.js')].map((f) => { try { f() } catch (e) { return e.name } }).join()"),
        "TypeError,SyntaxError,SecurityError,TypeError,TypeError"
    );
}

#[test]
fn ending_a_worker() {
    let mut page = Page::new(&[
        ("w.js", "postMessage('up'); onmessage = () => { postMessage('in'); for (;;); }"),
        ("c.js", "setTimeout(() => postMessage('timer')); postMessage('a'); close(); postMessage('b'); Promise.resolve().then(() => postMessage('c'))"),
        ("wait.js", "importScripts('never.js')"),
    ]);
    page.worker("{}");
    page.run("w.postMessage(0)");
    page.until("seen.length === 2");
    let handles = page.js.workers();
    assert_eq!(handles.len(), 1);
    std::thread::sleep(Duration::from_millis(30));
    assert!(handles[0].busy_for().unwrap() >= Duration::from_millis(20));
    // In the middle of an endless loop, without waiting for it.
    let start = Instant::now();
    page.run("w.terminate(); w.postMessage(1); w.terminate()");
    assert!(page.js.workers().is_empty());
    page.js.run_until_idle(Duration::from_millis(50));
    assert_eq!(page.run("[seen.join(), failed.length].join()"), "up,in,0");
    assert!(start.elapsed() < Duration::from_secs(5));

    page.run("var log = []; const c = new Worker('c.js'); c.onmessage = (e) => log.push(e.data)");
    page.until("log.length === 3");
    let start = Instant::now();
    while !page.js.workers().is_empty() {
        assert!(start.elapsed() < Duration::from_secs(10));
        page.turn();
    }
    assert_eq!(page.run("log.join()"), "a,b,c");

    // A watchdog on another thread.
    page.worker("{}");
    page.run("w.postMessage(0)");
    page.until("seen.length === 2");
    let handle = page.js.workers().remove(0);
    std::thread::spawn(move || handle.terminate())
        .join()
        .unwrap();
    page.until("failed.length === 1");
    assert_eq!(page.run("failed[0]"), "the worker was stopped");
    assert!(page.js.workers().is_empty());

    // One that waits for a script nobody will deliver, and the end of the page
    // with one that runs.
    page.run("const x = new Worker('wait.js'), y = new Worker('w.js'); y.postMessage(0)");
    for _ in 0..20 {
        page.turn();
    }
    let start = Instant::now();
    drop(page);
    assert!(start.elapsed() < Duration::from_secs(2));
}

#[test]
fn limits_hold() {
    let mut config = JsConfig::default();
    config.limits.workers = 3;
    config.limits.worker_heap = 16 << 20;
    let mut page = Page::with(
        config,
        &[
            ("w.js", "onmessage = (e) => { if (e.data === 'eat') { for (let i = 0; i < 40; i++) try { new ArrayBuffer(1e9) } catch {} const a = []; for (;;) a.push(new Array(1000).fill(a.length)); } if (e.data === 'buffers') { const b = []; try { for (;;) b.push(new ArrayBuffer(1 << 20)) } catch (x) { postMessage(x.name) } } else postMessage(e.data) }"),
        ],
    );
    page.worker("{}");
    page.run("w.postMessage('buffers')");
    page.until("seen.length === 1");
    assert_eq!(page.run("seen[0]"), "RangeError");
    page.run("w.postMessage('eat')");
    page.until("failed.length > 0");
    let start = Instant::now();
    while !page.js.workers().is_empty() {
        assert!(start.elapsed() < Duration::from_secs(10));
        page.turn();
    }
    // The page itself is fine.
    assert_eq!(page.run("1 + 1"), "2");
    page.run("var many = [], over = 0; for (let i = 0; i < 10; i++) { const v = new Worker('w.js'); v.onerror = () => over++; many.push(v) }");
    page.until("over === 7");
    assert_eq!(page.js.workers().len(), 3);
    // Those that ended make room.
    page.run("many.forEach((v) => v.terminate())");
    page.worker("{}");
    page.run("w.postMessage('ok')");
    page.until("seen.length === 1");
    assert_eq!(page.run("failed.length"), "0");
}

#[test]
fn message_bombs() {
    let mut page = Page::new(&[
        ("w.js", "onmessage = (e) => { if (e.data === 'go') { let n = 0; try { for (;; n++) postMessage(n) } catch (x) { postMessage2 = x.name } onmessage = () => postMessage([postMessage2, n]) } else for (;;); }"),
    ]);
    page.worker("{}");
    page.run("w.postMessage('go')");
    // The page does not look, so the worker is stopped by the limit.
    let start = Instant::now();
    while page.js.pending(Duration::ZERO).tasks < 100_000
        || page.js.workers()[0].busy_for().is_some()
    {
        assert!(start.elapsed() < Duration::from_secs(60));
        let asked = std::mem::take(&mut page.host.0.borrow_mut().asked);
        for r in asked {
            let source = page.host.0.borrow().files[&r.url].clone();
            let source = WorkerSource {
                mime: String::new(),
                url: r.url,
                source,
                allow_eval: true,
            };
            page.js.complete_worker_script(r.id, Ok(source));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    // Timers of the page get their turn between the messages.
    page.run("var at = -1; setTimeout(() => at = seen.length, 0)");
    page.until("at >= 0");
    assert!(page.run("at").parse::<u32>().unwrap() < 5);
    page.until("seen.length >= 100000");
    page.run("w.postMessage(0)");
    page.until("Array.isArray(seen.at(-1))");
    assert_eq!(
        page.run("[seen.at(-1)[0], seen.at(-1)[1] === seen.length - 1, seen.length > 1000].join()"),
        "QuotaExceededError,true,true"
    );
    // The other way: the worker never looks.
    page.worker("{}");
    assert_eq!(
        page.run("w.postMessage('hang'); let k = 0; try { for (;; k++) w.postMessage(k) } catch (e) { e.name + (k > 1000) }"),
        "QuotaExceededErrortrue"
    );
    assert_eq!(
        page.run("w.terminate(); const big = 'x'.repeat(1 << 24); const list = new Array(1000).fill(big); const p = new MessageChannel(); const q = new Worker('w.js'); [() => q.postMessage(list), () => structuredClone(list, { transfer: [p.port1] })].map((f) => { try { f(); return 'passed' } catch (e) { return e.name } }).join()"),
        "DataCloneError,DataCloneError"
    );
    // Cycles are fine, and depth ends as an error, not as a crash.
    assert_eq!(
        page.run("let o = {}; for (let i = 0; i < 1e5; i++) o = { o }; try { q.postMessage(o); 'passed' } catch (e) { e.name }"),
        "RangeError"
    );
    assert_eq!(page.run("1 + 1"), "2");
}

#[test]
fn blob_and_policy() {
    let mut page = Page::new(&[(
        "w.js",
        "try { postMessage(eval('1 + 1')) } catch (e) { postMessage(e.name) }",
    )]);
    page.run("var seen = []; const u = URL.createObjectURL(new Blob(['postMessage(location.protocol + location.origin); postMessage(eval(\"3\"))'])); const b = new Worker(u); URL.revokeObjectURL(u); b.onmessage = (e) => seen.push(e.data)");
    // The host is asked, but need not bring the source.
    let asked = page.host.0.borrow().asked[0].clone();
    assert!(asked.known && asked.kind == WorkerScriptKind::Classic && asked.referrer == PAGE);
    page.until("seen.length === 2");
    assert_eq!(page.run("seen.join()"), "blob:https://example.com,3");
    page.host.0.borrow_mut().no_eval = true;
    page.worker("{}");
    page.until("seen.length === 1");
    assert_eq!(page.run("seen[0]"), "EvalError");
    page.run("var gone = ''; new Worker(u).onerror = (e) => { gone = e.message }");
    page.until("gone !== ''");
}

#[test]
fn requests_and_logs_go_through_the_page() {
    let mut page = Page::new(&[("w.js", "console.warn('hey', 1); fetch('data.json').then((r) => r.text()).then(postMessage); const x = new XMLHttpRequest(); x.open('GET', '/x'); x.onload = () => postMessage(x.responseText); x.send(); setTimeout(() => postMessage('timer'), 20)")]);
    page.worker("{}");
    page.until("seen.length === 3");
    assert_eq!(
        page.run("seen.sort().join()"),
        "https://example.com/dir/data.json,https://example.com/x,timer"
    );
    assert!(page
        .host
        .0
        .borrow()
        .log
        .contains(&(LogLevel::Warn, "hey 1".to_owned())));
}

#[test]
fn requests_name_their_worker() {
    let mut page = Page::new(&[("w.js", "fetch('data.json').then(() => postMessage(1))")]);
    page.worker("{}");
    page.run("fetch('own'); const u = URL.createObjectURL(new Blob([\"fetch('https://example.com/b').then(() => postMessage(2))\"])); const b = new Worker(u); b.onmessage = w.onmessage");
    let mut seen = Vec::new();
    while seen.len() < 3 {
        page.js.run_until_idle(Duration::from_millis(50));
        page.js.wait_for_messages(Duration::from_millis(2));
        seen.append(&mut page.host.0.borrow_mut().fetches.clone());
        page.turn();
    }
    seen.sort_by(|a, b| a.url.cmp(&b.url));
    let who = |i: usize| seen[i].worker.as_ref();
    let blob = who(0).unwrap();
    assert!(blob.url.starts_with("blob:https://example.com/"));
    assert_eq!((blob.id, &*blob.origin), (2, "https://example.com"));
    let script = who(1).unwrap();
    assert_eq!(script.url, "https://example.com/dir/w.js");
    assert_eq!((script.id, &*script.origin), (1, "https://example.com"));
    assert_eq!(who(2), None);
    page.until("seen.length === 2");
}

/// A worker from a `data:` URL is not the page: it must not read what only the
/// page may.
#[test]
fn a_worker_without_an_origin_gets_nothing_of_the_page() {
    let code = "const go = (...a) => fetch(...a).then(async (r) => postMessage([r.type, r.status, (await r.text()).length > 0]), (e) => postMessage(e.name)); onmessage = (e) => go(...e.data); postMessage(self.origin)";
    let start = format!(
        "var seen = []; var w = new Worker('data:text/javascript,{}'); w.onmessage = (e) => seen.push(e.data); var n = 0; var go = (...a) => {{ seen = []; w.postMessage(a) }}",
        code.replace('\'', "\\'").replace(' ', "%20")
    );
    let mut page = Page::new(&[]);
    page.host.0.borrow_mut().files.insert(
        format!("data:text/javascript,{}", code.replace(' ', "%20")),
        code.to_owned(),
    );
    page.run(&start);
    page.until("seen.length === 1");
    assert_eq!(page.run("seen[0]"), "null");
    let ask = |page: &mut Page, args: &str| {
        page.run(&format!("go({args})"));
        page.until("seen.length === 1");
        page.run("JSON.stringify(seen[0])")
    };
    let secret = "'https://example.com/secret'";
    assert_eq!(ask(&mut page, secret), r#""TypeError""#);
    assert_eq!(
        page.host.0.borrow().options.last().unwrap().credentials,
        FetchCredentials::Omit
    );
    let refused = page.host.0.borrow().options.len();
    for init in [
        "{ method: 'POST', body: 'x' }",
        "{ headers: { 'x-own': '1' } }",
        "{ mode: 'same-origin' }",
    ] {
        let args = format!("{secret}, {init}");
        assert_eq!(ask(&mut page, &args), r#""TypeError""#, "{init}");
    }
    assert_eq!(page.host.0.borrow().options.len(), refused);
    assert_eq!(
        ask(&mut page, &format!("{secret}, {{ mode: 'no-cors' }}")),
        r#"["opaque",0,false]"#
    );
    assert_eq!(
        ask(
            &mut page,
            "'https://other.org/x', { credentials: 'include' }"
        ),
        r#"["cors",200,true]"#
    );
    assert_eq!(
        ask(&mut page, "URL.createObjectURL(new Blob(['x']))"),
        r#""TypeError""#
    );
    page.host
        .0
        .borrow_mut()
        .headers
        .push(("Access-Control-Allow-Origin".to_owned(), "*".to_owned()));
    assert_eq!(ask(&mut page, secret), r#"["cors",200,true]"#);
    // A host that knows what an origin is decides by itself.
    page.host.0.borrow_mut().headers.clear();
    page.host.0.borrow_mut().knows_origins = true;
    ask(
        &mut page,
        &format!("{secret}, {{ method: 'POST', body: 'x' }}"),
    );
    assert_eq!(page.host.0.borrow().options.len(), refused + 4);
}

#[test]
fn blobs_are_known_on_both_sides() {
    let mut page = Page::new(&[("w.js", "onmessage = async ({ data: [what, url] }) => { try { if (what === 'import') { importScripts(url); postMessage(self.brought); } else if (what === 'module') postMessage((await import(url)).default); else if (what === 'make') postMessage(URL.createObjectURL(new Blob(['from the worker'], { type: 'a/b' }))); else if (what === 'revoke') { URL.revokeObjectURL(url); postMessage('ok'); } else { const r = await fetch(url); postMessage([r.status, r.headers.get('content-type'), r.type, await r.text()].join()); } } catch (e) { postMessage(e.name) } }")]);
    page.worker("{}");
    page.run("var ask = (...a) => { seen = []; w.postMessage(a) }; var url = (s) => URL.createObjectURL(new Blob([s], { type: 'text/x' })); var b = url('some text')");
    let ask = |page: &mut Page, args: &str| {
        page.run(&format!("ask({args})"));
        page.until("seen.length === 1");
        page.run("seen[0]")
    };
    assert_eq!(ask(&mut page, "'fetch', b"), "200,text/x,basic,some text");
    assert_eq!(
        ask(&mut page, "'fetch', b + '#x'"),
        "200,text/x,basic,some text"
    );
    assert_eq!(ask(&mut page, "'import', url('self.brought = 7')"), "7");
    assert_eq!(ask(&mut page, "'module', url('export default 8')"), "8");
    page.run("URL.revokeObjectURL(b)");
    assert_eq!(ask(&mut page, "'fetch', b"), "TypeError");
    assert_eq!(ask(&mut page, "'import', b"), "NetworkError");
    // No host hears of any of it, except for the policy.
    assert!(page.host.0.borrow().fetches.is_empty());

    ask(&mut page, "'make'");
    page.run("var text = '', made = seen[0]; var look = () => { text = ''; fetch(made).then((r) => r.text()).then((t) => { text = t }, () => { text = 'gone' }) }; look()");
    page.until("text !== ''");
    assert_eq!(page.run("text"), "from the worker");
    // The host hears whose it is.
    let (made, own) = (page.run("made"), page.run("url('own')"));
    let blob = page.js.blob(&made).unwrap();
    assert_eq!((blob.mime.as_str(), blob.bytes.as_slice()), ("a/b", &b"from the worker"[..]));
    let worker = FetchWorker {
        id: page.js.workers()[0].id(),
        url: "https://example.com/dir/w.js".to_owned(),
        origin: "https://example.com".to_owned(),
    };
    assert_eq!(blob.maker, BlobMaker::Worker(worker));
    assert_eq!(page.js.blob(&own).unwrap().maker, BlobMaker::Document);
    assert_eq!(ask(&mut page, "'revoke', made"), "ok");
    page.host.0.borrow_mut().refuse = true;
    page.run("var known = (u) => { let k = ''; const x = new Worker(u); x.onerror = (e) => { text = e.message; e.preventDefault(); } }; text = ''; known(made)");
    page.until("text !== ''");
    assert_eq!(page.run("text"), "there is no such blob");
}

/// A worker from a `data:` URL is like nobody else. It cannot read a blob of the
/// page by importing it either, only what it has made itself.
#[test]
fn a_worker_of_nobody_imports_no_blob_of_the_page() {
    const CODE: &str = "onmessage = ({ data }) => { \
        const url = data || URL.createObjectURL(new Blob(['{\"k\":1}'], { type: 'text/json' })); \
        import(url, { with: { type: 'json' } }).then((m) => postMessage(m.default.k), () => postMessage('error')) }";
    for (url, theirs) in [
        ("data:text/javascript,w", "error"),
        ("https://example.com/dir/w.js", "1"),
    ] {
        let mut page = Page::new(&[]);
        page.host.0.borrow_mut().files.insert(url.to_owned(), CODE.to_owned());
        page.run(&format!("var seen = []; var w = new Worker('{url}', {{ type: 'module' }}); w.onmessage = (e) => seen.push(e.data)"));
        page.run("w.postMessage(URL.createObjectURL(new Blob(['{\"k\":1}'], { type: 'text/json' })))");
        page.until("seen.length === 1");
        assert_eq!(page.run("seen[0]"), theirs, "{url}");
        page.run("w.postMessage('')");
        page.until("seen.length === 2");
        assert_eq!(page.run("seen[1]"), "1", "{url}");
    }
}

#[test]
fn code_caches_of_workers() {
    let filler: String = (0..80)
        .map(|i| format!("function unused{i}() {{ return [1, 2, 3].map((x) => x * 2); }}\n"))
        .collect();
    let main = format!("{filler} importScripts('i.js'); postMessage(used(1))");
    let import = format!("{filler} function used(a) {{ return a + 1 }}");
    let caches = {
        let mut page = Page::new(&[("w.js", &main), ("i.js", &import)]);
        page.host.0.borrow_mut().caches = Some(HashMap::new());
        page.worker("{}");
        page.until("seen.length === 1");
        assert_eq!(page.js.workers()[0].code_cache_hits(), 0);
        let start = Instant::now();
        while page.host.0.borrow().caches.as_ref().unwrap().len() < 2 {
            assert!(start.elapsed() < Duration::from_secs(30));
            page.turn();
        }
        let caches = page.host.0.borrow().caches.clone();
        caches
    };
    let mut page = Page::new(&[("w.js", &main), ("i.js", &import)]);
    page.host.0.borrow_mut().caches = caches;
    page.worker("{}");
    page.until("seen.length === 1");
    let start = Instant::now();
    while page.js.workers()[0].code_cache_hits() < 2 {
        assert!(start.elapsed() < Duration::from_secs(30));
        page.turn();
    }
}

#[test]
fn timers_of_workers_count() {
    let mut page = Page::new(&[("w.js", "setTimeout(() => {}, 60000); postMessage(1)")]);
    page.worker("{}");
    page.until("seen.length === 1");
    while page.js.pending(Duration::ZERO).workers > 0 {
        page.turn();
    }
    let timers = |page: &Page, s| page.js.pending(Duration::from_secs(s)).timers;
    assert_eq!(timers(&page, 1), 0);
    assert_eq!(timers(&page, 100), 1);
    page.run("w.terminate()");
    assert_eq!(timers(&page, 100), 0);
}

#[test]
fn broadcast_channels() {
    let group = BroadcastGroup::default();
    let open = |url: &str| {
        let mut page = Page::new(&[(
            "w.js",
            "const c = new BroadcastChannel('news'); c.onmessage = (e) => c.postMessage(['worker', e.data.n, e.origin]); postMessage('ready')",
        )]);
        page.host.0.borrow_mut().group = Some(group.clone());
        if url != PAGE {
            page.js = JsRuntime::new(
                JsConfig::default(),
                Box::new(page.host.clone()),
                lean_dom::parse_html(b"<p>", None),
                url,
            )
            .unwrap();
        }
        page.run("var got = []; var a = new BroadcastChannel('news'); a.onmessage = (e) => got.push(e.data); const other = new BroadcastChannel('else'); other.onmessage = () => got.push('wrong')");
        page
    };
    let (mut one, mut two, mut foreign) = (open(PAGE), open(PAGE), open("https://elsewhere.com/"));
    one.worker("{}");
    one.until("seen.length === 1");
    two.run("a.postMessage({ n: 4 })");
    one.until("got.length === 2");
    two.until("got.length === 1");
    foreign.turn();
    assert_eq!(
        one.run("JSON.stringify(got)"),
        r#"[{"n":4},["worker",4,"https://example.com"]]"#
    );
    assert_eq!(two.run("got[0].join()"), "worker,4,https://example.com");
    assert_eq!(foreign.run("got.length"), "0");
    // Closed ones hear nothing and say nothing.
    assert_eq!(
        one.run("a.close(); try { a.postMessage(1) } catch (e) { e.name }"),
        "InvalidStateError"
    );
    drop(one);
    two.run("a.postMessage(1)");
    two.turn();
    assert_eq!(two.run("got.length"), "1");
}

#[test]
fn locks_are_shared_by_pages_and_workers() {
    let group = BroadcastGroup::default();
    let open = || {
        let page = Page::new(&[(
            "w.js",
            "navigator.locks.request('x', () => new Promise(() => postMessage('has it')))",
        )]);
        page.host.0.borrow_mut().group = Some(group.clone());
        page
    };
    let (mut one, mut two) = (open(), open());
    one.run("var got = [], free; var ask = (...a) => navigator.locks.request(...a).then((v) => got.push(v), (e) => got.push(e.name));
        ask('x', (lock) => { got.push(lock.name + lock.mode + (lock instanceof Lock)); return new Promise((ok) => free = ok); })");
    one.until("got.length === 1");
    // Who has one must not stop.
    let holds = |page: &Page| page.js.pending(Duration::ZERO).locks;
    assert_eq!((holds(&one), holds(&two)), (1, 0));
    assert!(!one.js.pending(Duration::ZERO).can_freeze());
    two.run("var got = []; var ask = (...a) => navigator.locks.request(...a).then((v) => got.push(v), (e) => got.push(e.name));
        ask('x', { ifAvailable: true }, (lock) => lock); ask('y', { mode: 'shared' }, async (lock) => lock.mode)");
    two.until("got.length === 2");
    assert_eq!(two.run("JSON.stringify(got)"), r#"[null,"shared"]"#);
    assert_eq!(holds(&two), 0);
    // The worker waits until the page lets go, and its end frees the lock.
    two.worker("{}");
    two.run("got = []; navigator.locks.query().then((all) => got.push(all.held[0].name, all.held.length))");
    two.until("got.length === 2");
    assert_eq!(two.run("got.join() + seen.length"), "x,10");
    // Its worker waits.
    let start = Instant::now();
    while holds(&two) != 1 {
        assert!(start.elapsed() < Duration::from_secs(20));
        two.turn();
    }
    one.run("free('done')");
    one.until("got.length === 2");
    two.until("seen.length === 1");
    one.run("got = got.slice(1); ask('x', () => 'after the worker')");
    one.turn();
    assert_eq!(one.run("got.join()"), "done");
    two.run("w.terminate()");
    one.until("got.length === 2");
    // So does the end of a page.
    two.run("got = []; ask('x', () => new Promise(() => got.push('two')))");
    two.until("got.length === 1");
    one.run("got = []; ask('x', () => 'after the page'); var stop = new AbortController(); ask('x', { signal: stop.signal }, () => 'never'); stop.abort()");
    one.until("got.length === 1");
    drop(two);
    one.until("got.length === 2");
    assert_eq!(one.run("got.join()"), "AbortError,after the page");
    // Many who ask what there is get an answer each, and what has come before counts.
    one.run("got = []; for (let i = 0; i < 300; i++) { ask('n' + i, () => new Promise(() => {})); navigator.locks.query().then((all) => got.push(all)); }");
    one.until("got.length === 300");
    assert_eq!(one.run("got.every((all, i) => all.held.length > i) && got[0] !== got[1] && got[298] !== got[299]"), "true");
    // One that is stolen, and what cannot be asked for.
    one.run("got = []; ask('x', () => new Promise(() => ask('x', { steal: true }, () => 'thief')))");
    one.until("got.length === 2");
    assert_eq!(one.run("got.sort().join()"), "AbortError,thief");
    one.run("got = []; ask('-x', () => 0); ask('x', { steal: true, ifAvailable: true }, () => 0); ask('x', { mode: 'y' }, () => 0); ask('x'); ask('x', () => { throw new RangeError() })");
    one.until("got.length === 5");
    assert_eq!(one.run("got.sort().join()"), "NotSupportedError,NotSupportedError,RangeError,TypeError,TypeError");
}

#[test]
fn a_new_document_ends_the_workers() {
    let mut page = Page::new(&[("w.js", "setInterval(() => postMessage(1), 1)")]);
    page.worker("{}");
    page.until("seen.length > 2");
    let doc = lean_dom::parse_html(b"<p>", None);
    page.js.replace_document(doc, PAGE).unwrap();
    assert!(page.js.workers().is_empty());
    page.run("var seen = 0; onmessage = () => seen++");
    for _ in 0..5 {
        page.turn();
    }
    assert_eq!(page.run("seen"), "0");
}

#[test]
fn freezing_and_pressure() {
    let mut page = Page::new(&[("w.js", "let n = 0; setInterval(() => postMessage(n++), 1); onmessage = () => postMessage('answer')")]);
    page.worker("{}");
    page.until("seen.length > 2");
    assert!(page.js.pending(Duration::ZERO).workers <= 1);
    page.js.set_activity(Activity::Frozen);
    std::thread::sleep(Duration::from_millis(50));
    page.js.set_activity(Activity::Frozen);
    let waiting = page.js.pending(Duration::ZERO).tasks;
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(page.js.pending(Duration::ZERO).tasks, waiting);
    page.js.low_memory(MemoryPressure::Critical);
    page.js.set_activity(Activity::Active);
    page.run("w.postMessage(1)");
    page.until("seen.includes('answer')");
    assert!(page.js.memory_usage().worker_heaps > 0);
}

#[test]
fn hostile_calls_in_a_worker() {
    let mut page = Page::new(&[(
        "w.js",
        r#"
        let state = 7, n = 0, threw = 0;
        const random = (k) => { state = (Math.imul(state, 1103515245) + 12345) >>> 0; return (state >>> 8) % k; };
        const language = new Set('Object Function Array Number parseFloat parseInt Infinity NaN undefined Boolean String Symbol Date Promise RegExp Error AggregateError EvalError RangeError ReferenceError SyntaxError TypeError URIError JSON Math Intl ArrayBuffer Atomics Uint8Array Int8Array Uint16Array Int16Array Uint32Array Int32Array Float16Array Float32Array Float64Array Uint8ClampedArray BigUint64Array BigInt64Array DataView Map BigInt Set Iterator WeakMap WeakSet WeakRef Proxy Reflect FinalizationRegistry SuppressedError DisposableStack AsyncDisposableStack decodeURI decodeURIComponent encodeURI encodeURIComponent escape unescape eval isFinite isNaN WebAssembly Temporal'.split(' '));
        const found = [], seen = new Set(), made = [];
        const collect = (o, depth) => {
          if ((typeof o !== 'object' && typeof o !== 'function') || o === null || seen.has(o)) return;
          seen.add(o);
          for (const k of Reflect.ownKeys(o)) {
            // Those of the language may take for ever, e.g. with a length of 1e10.
            if (/^(close|importScripts|console|constructor)$/.test(String(k)) || (depth === 0 && language.has(k))) continue;
            const d = Reflect.getOwnPropertyDescriptor(o, k);
            for (const f of [d.get, d.set, d.value]) if (typeof f === 'function') found.push([f, o]);
            if (depth < 3) collect(d.value, depth + 1);
            if (d.get && depth === 0) try { collect(o[k], 1) } catch {}
          }
          collect(Object.getPrototypeOf(o), depth + 1);
        };
        collect(self, 0);
        const evil = { toString() { throw 1 }, get length() { return random(3) }, get transfer() { return [new ArrayBuffer(1)] }, *[Symbol.iterator]() { yield evil } };
        const values = [undefined, null, 0, -1, 1e10, NaN, '', 'x', '\ud800', 'blob:x', 'http://[', {}, [], evil, new Proxy({}, {}), () => evil, Symbol(), 5n, self, new Uint8Array(3), new ArrayBuffer(2)];
        const pick = (l) => l[random(l.length)];
        // Kept, as the calls may take the prototype from `self`.
        const { log } = console;
        for (; n < 60000; n++) {
          const [f, home] = n < found.length * 2 ? found[n % found.length] : pick(found);
          try {
            const args = Array.from({ length: random(4) }, () => random(3) ? pick(values) : pick(made) ?? evil);
            const r = random(3) ? Reflect.apply(f, random(2) ? home : pick(made) ?? home, args) : Reflect.construct(f, args);
            if (typeof r === 'object' && r) { made[random(200)] = r; r.catch?.(() => {}); }
          } catch { threw++ }
        }
        log(['done', found.length > 200, threw > 0].join());
        "#,
    )]);
    page.run("const w = new Worker('w.js'); w.onerror = (e) => e.preventDefault(); 0");
    let start = Instant::now();
    while page.host.0.borrow().log.last().map(|l| l.1.as_str()) != Some("done,true,true") {
        assert!(start.elapsed() < Duration::from_secs(30));
        page.turn();
    }
}

#[test]
fn stacks_in_workers_have_an_end() {
    let mut page = Page::new(&[(
        "w.js",
        "const f = () => 1 + f(); try { f() } catch (e) { postMessage(e.name) } \
         try { let o = {}; for (let i = 0; i < 1e5; i++) o = { o }; postMessage(o) } catch (e) { postMessage(e.name) } \
         try { postMessage(JSON.parse('['.repeat(1e6))) } catch (e) { postMessage(e.name.endsWith('Error')) }",
    )]);
    page.worker("{}");
    page.until("seen.length === 3");
    assert_eq!(page.run("seen.join()"), "RangeError,RangeError,true");
}

/// Whoever answers for the host: a worker has the origin of the page that made
/// it.
#[test]
fn a_first_script_from_another_origin_is_refused() {
    let host = Host::default();
    let doc = lean_dom::parse_html(b"<p>", None);
    let mut js = JsRuntime::new(JsConfig::default(), Box::new(host.clone()), doc, PAGE).unwrap();
    js.eval("w = new Worker('w.js'); w.onerror = () => { said = 'refused' }; w.onmessage = (e) => { said = e.data }; said = ''", "test.js").unwrap();
    let request = host.0.borrow_mut().asked.remove(0);
    let source = WorkerSource { url: "https://victim.test/x.js".into(), mime: String::new(), source: "postMessage(origin)".into(), allow_eval: true };
    js.complete_worker_script(request.id, Ok(source));
    let start = Instant::now();
    while js.eval("said", "test.js").unwrap().to_string().is_empty() {
        assert!(start.elapsed() < Duration::from_secs(20));
        js.run_until_idle(Duration::from_millis(5));
    }
    assert_eq!(js.eval("said", "test.js").unwrap().to_string(), "refused");
}

/// V8 compiles WebAssembly on other threads and finishes on that of the runtime,
/// which may be asleep by then. Squoosh waited for its encoder for good.
#[test]
fn webassembly_that_is_compiled_wakes_who_waits() {
    const TIMES: &str = "const bytes = new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0, 1, 4, 1, 96, 0, 0, 3, 2, 1, 0, 10, 4, 1, 2, 0, 11]); \
        const times = async (n) => { for (let i = 0; i < n; i++) await WebAssembly.instantiate(bytes.slice()); return 'compiled'; };";
    let worker = format!("{TIMES} onmessage = async (e) => postMessage(await times(e.data));");
    let mut page = Page::new(&[("w.js", &worker)]);
    page.worker("{}");
    page.run("w.postMessage(5)");
    page.until("seen.join() === 'compiled'");
    // The page itself, which only does something once it is told to.
    page.run(&format!("{TIMES} times(5).then((x) => seen.push(x)); 0"));
    while page.run("seen.length") != "2" {
        page.js.run_until_idle(Duration::from_millis(100));
        assert!(page.run("seen.length") == "2" || page.js.wait_for_messages(Duration::from_secs(10)));
    }
}

#[test]
fn worker_and_page_see_the_system_network_state() {
    let mut page = Page::new(&[("w.js", "postMessage([navigator.onLine, 'ononline' in self, 'onoffline' in self])")]);
    page.worker("{}");
    page.until("seen.length === 1");
    assert_eq!(page.run("seen[0][0] === navigator.onLine && seen[0][1] && seen[0][2]"), "true");
}
