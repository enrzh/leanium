//! Answers that arrive bit by bit, `EventSource`, beacons, and `performance`.
#[macro_use]
mod common;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use common::{check, run};
use lean_js::{
    FetchMode, FetchOptions, FetchRequest, FetchResponse, JsConfig, JsHost, JsRuntime, LogLevel,
    WorkerRequest, WorkerSource,
};

#[derive(Default)]
struct Net {
    now: f64,
    requests: Vec<(FetchRequest, FetchOptions)>,
    aborted: Vec<u32>,
    refuse: bool,
    scripts: Vec<WorkerRequest>,
}

#[derive(Clone, Default)]
struct Host(Rc<RefCell<Net>>);

impl JsHost for Host {
    no_trusted_types!();
    fn log(&mut self, _: LogLevel, _: &str) {}
    fn now(&mut self) -> f64 {
        self.0.borrow().now
    }
    fn fetch_with(&mut self, request: FetchRequest, options: FetchOptions) -> Result<(), String> {
        let net = &mut *self.0.borrow_mut();
        if net.refuse {
            return Err("no".to_owned());
        }
        net.requests.push((request, options));
        Ok(())
    }
    fn abort_fetch(&mut self, id: u32) {
        self.0.borrow_mut().aborted.push(id);
    }
    fn worker_script(&mut self, request: &WorkerRequest) -> Result<(), String> {
        self.0.borrow_mut().scripts.push(request.clone());
        Ok(())
    }
}

struct Page(JsRuntime, Host);

impl Page {
    fn new() -> Page {
        let host = Host::default();
        let doc = lean_dom::parse_html(b"<p>", None);
        let url = "https://a.example/x/y";
        let js = JsRuntime::new(JsConfig::default(), Box::new(host.clone()), doc, url).unwrap();
        assert!(js.uses_snapshot());
        let mut page = Page(js, host);
        page.run("var log = []; var take = () => { return log.splice(0).join('|') }");
        page
    }
    /// Runs it and what follows; returns what it logged.
    fn run(&mut self, source: &str) -> String {
        let result = run(&mut self.0, &format!("{source}; 0"));
        assert_eq!(result, "0", "{source}");
        self.settle()
    }
    fn settle(&mut self) -> String {
        self.0.run_until_idle(Duration::from_millis(100));
        run(&mut self.0, "take()")
    }
    /// The number of the last request.
    fn last(&self) -> u32 {
        self.1 .0.borrow().requests.last().unwrap().0.id
    }
    fn begin(&mut self, id: u32, kind: &str, body: &str) -> String {
        let response = FetchResponse {
            status: 200,
            url: "https://a.example/s".to_owned(),
            headers: vec![("Content-Type".to_owned(), kind.to_owned())],
            body: body.as_bytes().to_vec(),
        };
        self.0.begin_response(id, response);
        self.settle()
    }
    fn more(&mut self, id: u32, body: &str) -> String {
        self.0.response_data(id, body.as_bytes().to_vec());
        self.settle()
    }
    fn end(&mut self, id: u32) -> String {
        self.0.end_response(id, Ok(()));
        self.settle()
    }
    fn aborted(&self) -> Vec<u32> {
        std::mem::take(&mut self.1 .0.borrow_mut().aborted)
    }
    fn wait(&mut self, ms: f64) {
        self.1 .0.borrow_mut().now += ms;
    }
}

#[test]
fn bodies_are_read_as_they_arrive() {
    let mut p = Page::new();
    p.run("var d = new TextDecoder(); fetch('/s').then(async (r) => { log.push(r.status); for await (const c of r.body) log.push(d.decode(c)); log.push('end') })");
    let id = p.last();
    assert_eq!(p.begin(id, "text/plain", "a"), "200|a");
    assert_eq!(p.0.pending(Duration::ZERO).fetches, 1);
    assert_eq!(p.more(id, ""), "");
    assert_eq!(p.more(id, "bc"), "bc");
    assert_eq!(p.0.response_backlog(id), 0);
    assert_eq!(p.end(id), "end");
    assert_eq!(p.0.pending(Duration::ZERO).fetches, 0);
    assert_eq!(p.more(id, "late"), "");
    // Nobody reads: it waits, and the host sees that.
    p.run("fetch('/s').then((r) => { res = r }); var res");
    let id = p.last();
    p.begin(id, "text/plain", "12345");
    assert_eq!(p.0.response_data(id, vec![b'6'; 100]), 105);
    p.end(id);
    p.run("res.text().then((t) => log.push(t.length))");
    assert_eq!(p.settle(), "");
    assert_eq!(p.0.response_backlog(id), 0);
    // The whole at once is as before; a copy reads the same.
    p.run("fetch('/s').then(async (r) => { const c = r.clone(); log.push(await r.text(), await c.text(), r.bodyUsed) })");
    let id = p.last();
    p.begin(id, "text/plain", "x");
    p.more(id, "y");
    assert_eq!(p.end(id), "xy|xy|true");
    // What is done with the stream of a copy is nothing to the other.
    assert_eq!(p.run("var r = new Response('all'), c = r.clone(); c.body.cancel(); r.text().then((t) => log.push(t, c.bodyUsed))"), "all|true");
    assert_eq!(p.run("r = new Response('all'); c = r.clone(); c.body.getReader(); log.push(r.bodyUsed, r.body.locked); r.text().then((t) => log.push(t))"), "false|false|all");
    assert_eq!(p.aborted(), []);
}

#[test]
fn a_body_may_break_off() {
    let mut p = Page::new();
    p.run("fetch('/s').then((r) => r.text()).then(log.push, (e) => log.push(e.name))");
    let id = p.last();
    p.begin(id, "text/plain", "x");
    p.0.end_response(id, Err("reset".into()));
    assert_eq!(p.settle(), "TypeError");
    // Script does not want it, before and after the headers.
    p.run("var c = new AbortController(); fetch('/s', { signal: c.signal }).catch((e) => log.push(e.name))");
    let id = p.last();
    assert_eq!(p.run("c.abort()"), "AbortError");
    assert_eq!(p.aborted(), [id]);
    assert_eq!(p.begin(id, "text/plain", "x"), "");
    p.run("c = new AbortController(); fetch('/s', { signal: c.signal }).then((r) => r.text()).catch((e) => log.push(e.name))");
    let id = p.last();
    p.begin(id, "text/plain", "x");
    assert_eq!(p.run("c.abort()"), "AbortError");
    assert_eq!(p.aborted(), [id]);
    assert_eq!(p.more(id, "x"), "");
    p.run("fetch('/s').then((r) => r.body.cancel()).then(() => log.push('ok'))");
    let id = p.last();
    assert_eq!(p.begin(id, "text/plain", "x"), "ok");
    assert_eq!(p.aborted(), [id]);
    // An aborted signal does nothing to what is complete.
    p.run("c = new AbortController(); fetch('/s', { signal: c.signal }).then((r) => r.text()).then((t) => log.push(t))");
    let id = p.last();
    p.begin(id, "text/plain", "x");
    assert_eq!(p.end(id), "x");
    p.run("c.abort()");
    assert_eq!(p.aborted(), []);
}

#[test]
fn body_text_stream_decodes_request_and_response() {
    let mut p = Page::new();
    assert_eq!(
        p.run(
            "ReadableStream.prototype.pipeThrough = () => { throw Error('replaced') };
             (async () => {
               for (const body of [new Request('/r', {method:'POST', body:'first'}), new Response('second')]) {
                 for await (const chunk of body.textStream()) log.push(chunk);
                 log.push(body.bodyUsed);
               }
             })()"
        ),
        "first|true|second|true"
    );
}

#[test]
fn xhr_gets_the_whole() {
    let mut p = Page::new();
    let ask = "var x = new XMLHttpRequest(); x.open('GET', '/s'); x.onload = () => log.push(x.responseText); x.onerror = () => log.push('error'); x.send()";
    p.run(ask);
    let id = p.last();
    assert_eq!(p.begin(id, "text/plain", "a"), "");
    assert_eq!(p.more(id, "b"), "");
    assert_eq!(p.end(id), "ab");
    p.run(ask);
    let id = p.last();
    p.begin(id, "text/plain", "a");
    p.run("x.abort()");
    assert_eq!(p.aborted(), [id]);
}

const EVENTS: &str = "var s = new EventSource('/s'); s.onopen = () => log.push('open'); s.onmessage = (e) => log.push(e.data + ',' + e.lastEventId + ',' + e.origin); s.addEventListener('own', (e) => log.push('own ' + e.data)); s.onerror = () => log.push('error ' + s.readyState)";

#[test]
fn event_source() {
    let mut p = Page::new();
    p.run(EVENTS);
    check(
        &mut p.0,
        &[
            (
                "[s.url, s.readyState, s.withCredentials, EventSource.CLOSED].join()",
                "https://a.example/s,0,false,2",
            ),
            (
                "try { new EventSource('https://[') } catch (e) { e.name }",
                "SyntaxError",
            ),
        ],
    );
    let id = p.last();
    {
        let net = p.1 .0.borrow();
        let headers = &net.requests[0].0.headers;
        assert!(
            headers.contains(&("accept".into(), "text/event-stream".into())),
            "{headers:?}"
        );
    }
    let kind = "text/event-stream; charset=utf-8";
    assert_eq!(p.begin(id, kind, "\u{feff}: hello\ndata: a\n"), "open");
    assert_eq!(p.more(id, "data:b\nid: 7\n\r"), "a\nb,7,https://a.example");
    assert_eq!(p.more(id, "\nevent: own\r\nda"), "");
    assert_eq!(p.more(id, "ta: c\r\n\r"), "own c");
    assert_eq!(
        p.more(id, "\nid: 8\n\ndata\n\nretry: 50\nnonsense: 1\n\n"),
        ",8,https://a.example"
    );
    // It connects again, with the last id.
    assert_eq!(p.end(id), "error 0");
    assert_eq!(p.last(), id);
    p.wait(60.0);
    p.settle();
    let next = p.last();
    assert_ne!(next, id);
    {
        let net = p.1 .0.borrow();
        let headers = &net.requests.last().unwrap().0.headers;
        assert!(
            headers.contains(&("last-event-id".into(), "8".into())),
            "{headers:?}"
        );
    }
    assert_eq!(
        p.begin(next, kind, "data: 1\n\n"),
        "open|1,8,https://a.example"
    );
    p.run("s.close()");
    assert_eq!(p.aborted(), [next]);
    assert_eq!(p.more(next, "data: 2\n\n"), "");
    assert_eq!(run(&mut p.0, "s.readyState"), "2");
    // Something else is the end of it.
    p.run(EVENTS);
    let id = p.last();
    assert_eq!(p.begin(id, "text/html", "data: 1\n\n"), "error 2");
    assert_eq!(p.aborted(), [id]);
    // So is a host that does not want to.
    p.1 .0.borrow_mut().refuse = true;
    assert_eq!(p.run(EVENTS), "error 2");
    p.1 .0.borrow_mut().refuse = false;
    // One that only knows whole answers.
    p.run(EVENTS);
    let id = p.last();
    let response = FetchResponse {
        status: 200,
        url: "https://a.example/s".into(),
        headers: vec![("content-type".into(), "text/event-stream".into())],
        body: b"data: x\n\n".to_vec(),
    };
    p.0.complete_fetch(id, Ok(response));
    assert_eq!(p.settle(), "open|x,,https://a.example|error 0");
}

/// The time for a line must not grow with the square of its length.
#[test]
fn a_long_line_of_an_event_source_in_many_pieces() {
    let mut p = Page::new();
    p.run("var s = new EventSource('/s'); s.onmessage = (e) => log.push(e.data.length)");
    let id = p.last();
    p.begin(id, "text/event-stream", "data:");
    let piece = "x".repeat(4096);
    let begun = Instant::now();
    for _ in 0..4096 {
        p.0.response_data(id, piece.as_bytes().to_vec());
        p.0.run_until_idle(Duration::from_millis(1));
    }
    assert_eq!(p.more(id, "\n\n"), "16777216");
    // About 34 GB to look at, if each piece means the whole line again.
    assert!(begun.elapsed() < Duration::from_secs(8), "{:?}", begun.elapsed());
}

#[test]
fn workers_read_streams() {
    let mut p = Page::new();
    p.run("var w = new Worker('/w.js'); w.onmessage = (e) => log.push(e.data)");
    let request = p.1 .0.borrow_mut().scripts.pop().unwrap();
    let source = "const c = new AbortController(); fetch('https://a.example/s', { signal: c.signal }).then(async (r) => { const d = new TextDecoder(); postMessage(r.status); for await (const x of r.body) postMessage(d.decode(x)); }).catch((e) => postMessage(e.name)); onmessage = () => c.abort()";
    let source = WorkerSource {
        mime: String::new(),
        url: request.url,
        source: source.into(),
        allow_eval: true,
    };
    p.0.complete_worker_script(request.id, Ok(source));
    let until = |p: &mut Page, what: &str| {
        let begin = Instant::now();
        let mut seen = String::new();
        loop {
            seen += &p.settle();
            let gone = p.1 .0.borrow().aborted.len();
            if seen == what
                || what.is_empty() && gone > 0
                || what == "?" && !p.1 .0.borrow().requests.is_empty()
            {
                break;
            }
            assert!(begin.elapsed() < Duration::from_secs(20), "{seen} {what}");
            p.0.wait_for_messages(Duration::from_millis(2));
        }
    };
    until(&mut p, "?");
    let id = p.last();
    let response = FetchResponse {
        status: 200,
        url: "https://a.example/s".into(),
        ..Default::default()
    };
    p.0.begin_response(id, response);
    until(&mut p, "200");
    p.0.response_data(id, b"one".to_vec());
    until(&mut p, "one");
    assert_eq!(p.0.response_backlog(id), 0);
    p.run("w.postMessage(0)");
    until(&mut p, "AbortError");
    until(&mut p, "");
    assert_eq!(p.aborted(), [id]);
    assert_eq!(p.0.pending(Duration::ZERO).fetches, 0);
}

#[test]
fn beacons() {
    let mut p = Page::new();
    check(
        &mut p.0,
        &[
            ("navigator.sendBeacon('/b', 'x=1')", "true"),
            (
                "navigator.sendBeacon('/b', new Blob(['{}'], { type: 'application/json' }))",
                "true",
            ),
            ("navigator.sendBeacon('/b')", "true"),
            ("navigator.sendBeacon('/b', 'x'.repeat(70000))", "false"),
            (
                "try { navigator.sendBeacon('data:,') } catch (e) { e.name }",
                "TypeError",
            ),
        ],
    );
    let net = p.1 .0.borrow();
    let (request, options) = &net.requests[0];
    assert_eq!(
        (&*request.method, request.body.as_deref()),
        ("POST", Some("x=1"))
    );
    assert!(options.keepalive);
    assert_eq!(options.mode, FetchMode::NoCors);
    assert_eq!(net.requests[1].1.mode, FetchMode::Cors);
    assert_eq!(net.requests.len(), 3);
}

#[test]
fn performance_entries() {
    let mut p = Page::new();
    p.run("performance.mark('early'); new PerformanceObserver((l, o) => log.push(l.getEntries().map((e) => e.name + e.entryType).join())).observe({ type: 'mark', buffered: true })");
    assert_eq!(
        p.run("performance.mark('a'); performance.measure('m', 'early', 'a')"),
        "amark"
    );
    check(
        &mut p.0,
        &[
            ("performance.getEntries().map((e) => e.name).sort().join()", "a,early,m"),
            ("performance.getEntriesByType('measure').length + performance.getEntriesByName('a', 'mark').length", "2"),
            ("performance.clearMeasures(); performance.getEntries().length", "2"),
            ("try { new PerformanceObserver(() => {}).observe({}) } catch (e) { e.name }", "TypeError"),
        ],
    );
}

/// `(module (func (export "f") (result i32) (i32.const 42)))`
const MODULE: &[u8] = b"\0asm\x01\0\0\0\x01\x05\x01\x60\0\x01\x7f\x03\x02\x01\0\x07\x05\x01\x01f\0\0\x0a\x06\x01\x04\0\x41\x2a\x0b";

impl Page {
    /// V8 compiles on other threads.
    fn compiled(&mut self) -> String {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            let out = self.settle();
            if !out.is_empty() || Instant::now() > end {
                return out;
            }
        }
    }
    fn begin_wasm(&mut self, id: u32, status: u16, kind: &str, body: &[u8]) {
        let response = FetchResponse {
            status,
            url: "https://a.example/s".to_owned(),
            headers: vec![("Content-Type".to_owned(), kind.to_owned())],
            body: body.to_vec(),
        };
        self.0.begin_response(id, response);
    }
}

#[test]
fn modules_are_compiled_as_they_arrive() {
    let mut p = Page::new();
    if run(&mut p.0, "typeof WebAssembly") == "undefined" {
        return;
    }
    p.run("var said = (e) => log.push(e.name)");
    // The promise of `fetch`, and pieces that end anywhere.
    p.run("WebAssembly.instantiateStreaming(fetch('/s'), {}).then((r) => log.push(r.instance.exports.f(), r.module instanceof WebAssembly.Module), said)");
    let id = p.last();
    p.begin_wasm(id, 200, "Application/WASM ", &MODULE[..11]);
    for piece in MODULE[11..].chunks(7) {
        assert_eq!(p.settle(), "");
        p.0.response_data(id, piece.to_vec());
    }
    p.0.end_response(id, Ok(()));
    assert_eq!(p.compiled(), "42|true");
    // One that script has made, and what is left of it.
    let bytes = format!("new Uint8Array({MODULE:?})");
    let out = |first: String, p: &mut Page| if first.is_empty() { p.compiled() } else { first };
    let first = p.run(&format!(
        "var made = (type, status = 200) => new Response({bytes}, {{ status, headers: type === undefined ? {{}} : {{ 'content-type': type }} }});
         var r = made('application/wasm'); WebAssembly.compileStreaming(r).then((m) => log.push(WebAssembly.Module.exports(m)[0].name, r.bodyUsed), said)"
    ));
    assert_eq!(out(first, &mut p), "f|true");
    // Script changes what it can.
    let first = p.run("Array.prototype[Symbol.iterator] = Response.prototype.arrayBuffer = null;
           Object.defineProperty(Response.prototype, 'headers', { value: null });
           WebAssembly.compileStreaming(made('application/wasm')).then((m) => log.push('ok'), said)");
    assert_eq!(out(first, &mut p), "ok");
}

#[test]
fn unfinished_wasm_streams_are_bounded() {
    let mut p = Page::new();
    if run(&mut p.0, "typeof WebAssembly") == "undefined" {
        return;
    }
    let out = p.run(
        r#"
        var controllers = [];
        var startWasm = () => {
            const body = new ReadableStream({ start(c) {
                controllers.push(c);
                c.enqueue(new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0]));
            } });
            const r = new Response(body, {headers: {'Content-Type': 'application/wasm'}});
            WebAssembly.compileStreaming(r).catch(e => log.push(e.name));
            return r;
        };
        for (let i = 0; i < 17; i++) startWasm();
    "#,
    );
    assert_eq!(if out.is_empty() { p.compiled() } else { out }, "TypeError");
    let out = p.run("controllers[0].error(new RangeError())");
    assert_eq!(
        if out.is_empty() { p.compiled() } else { out },
        "RangeError"
    );
    assert_eq!(p.run("var nextWasm = startWasm()"), "");
    assert_eq!(run(&mut p.0, "String(nextWasm.bodyUsed)"), "true");
}

#[test]
fn not_every_response_is_a_module() {
    let mut p = Page::new();
    if run(&mut p.0, "typeof WebAssembly") == "undefined" {
        return;
    }
    let bytes = format!("new Uint8Array({MODULE:?})");
    p.run(&format!(
        "var made = (type, status = 200, body = {bytes}) => new Response(body, {{ status, headers: type === undefined ? {{}} : {{ 'content-type': type }} }});
         var used = made('application/wasm'); used.text(); var locked = made('application/wasm'); locked.body.getReader();
         var words = made('application/wasm', 200, new ReadableStream({{ start(c) {{ c.enqueue('x') }} }}));
         var broken = made('application/wasm', 200, new ReadableStream({{ start(c) {{ c.error(new RangeError) }} }}));"
    ));
    for (source, want) in [
        ("made()", "TypeError"),
        ("made('')", "TypeError"),
        ("made('application/wasm; charset=x')", "TypeError"),
        ("made('text/plain')", "TypeError"),
        ("made('application/wasm', 404)", "TypeError"),
        ("Response.error()", "TypeError"),
        ("used", "TypeError"),
        ("locked", "TypeError"),
        ("words", "TypeError"),
        ("broken", "RangeError"),
        ("undefined", "TypeError"),
        ("new Uint8Array(8)", "TypeError"),
        ("Object.create(Response.prototype)", "TypeError"),
        ("Promise.reject(new SyntaxError)", "SyntaxError"),
        ("made('application/wasm', 200, '')", "CompileError"),
        ("made('application/wasm', 200, 'no module')", "CompileError"),
    ] {
        let mut out = p.run(&format!("WebAssembly.compileStreaming({source}).then(() => log.push('ok'), (e) => log.push(e.name))"));
        if out.is_empty() {
            out = p.compiled();
        }
        assert_eq!(out, want, "{source}");
    }
}

#[test]
fn a_module_may_break_off() {
    let mut p = Page::new();
    if run(&mut p.0, "typeof WebAssembly") == "undefined" {
        return;
    }
    let source = "var c = new AbortController(); WebAssembly.compileStreaming(fetch('/s', { signal: c.signal })).then(() => log.push('ok'), (e) => log.push(e.name))";
    p.run(source);
    let id = p.last();
    p.begin_wasm(id, 200, "application/wasm", &MODULE[..20]);
    p.settle();
    p.0.end_response(id, Err("reset".into()));
    assert_eq!(p.compiled(), "TypeError");
    p.run(source);
    let id = p.last();
    p.begin_wasm(id, 200, "application/wasm", &MODULE[..20]);
    p.settle();
    let mut out = p.run("c.abort()");
    if out.is_empty() {
        out = p.compiled();
    }
    assert_eq!(out, "AbortError");
    // A page that goes away meanwhile, with its document and as a whole.
    for _ in 0..2 {
        p.run(source);
        let id = p.last();
        p.begin_wasm(id, 200, "application/wasm", &MODULE[..20]);
        p.settle();
        let empty = lean_dom::parse_html(b"<p>", None);
        p.0.replace_document(empty, "https://a.example/y").unwrap();
        run(&mut p.0, "var log = []; var take = () => log.splice(0).join('|')");
    }
    p.run(source);
    let id = p.last();
    p.begin_wasm(id, 200, "application/wasm", &MODULE[..20]);
    p.settle();
}
