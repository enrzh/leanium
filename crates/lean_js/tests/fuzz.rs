//! Hostile pages must get exceptions, never bring down the process: a panic in
//! a native function aborts it.
mod common;
use std::time::Duration;

use common::{page, page_with, run};
use lean_js::{
    FetchResponse, JsConfig, JsLimits, JsRuntime, SocketMessage, WorkerHandle, WorkerSource,
};

const PAGE: &str = "<!DOCTYPE html><html><head><title>t</title></head><body>
    <div id=i class='a b' style='color: red'>x<p>y</p></div><form name=f><input name=n></form>
    <template><p></p></template><x-fuzz></x-fuzz></body></html>";

/// Walks the whole tree, which must still be one.
fn check_tree(js: &JsRuntime) -> usize {
    js.with_document(|d| {
        let mut count = 0;
        for n in d.descendants(d.root()) {
            let parent = d.parent(n).expect("a descendant has a parent");
            assert!(d.children(parent).any(|c| c == n));
            count += 1;
            assert!(count < 1_000_000);
        }
        count
    })
}

const ECHO: &str = "onmessage = (e) => { postMessage(e.data, e.ports); \
    if (Math.random() < 0.2) close(); if (Math.random() < 0.1) for (;;); }; setInterval(() => postMessage(0), 1)";

fn storm(policy: bool, before: &str, seeds: std::ops::Range<u32>, steps: u32) {
    storm_with(policy, false, before, seeds, steps);
}

fn storm_with(policy: bool, workers: bool, before: &str, seeds: std::ops::Range<u32>, steps: u32) {
    let limits = JsLimits {
        canvas_pixels: 1 << 16,
        canvas_total_pixels: 1 << 20,
        canvases: 100,
        timers: 200,
        nodes: 200_000,
        ..JsLimits::default()
    };
    let config = JsConfig {
        limits,
        ..JsConfig::default()
    };
    let (mut js, host) = page_with(config, PAGE);
    host.0.borrow_mut().online = true;
    host.0.borrow_mut().sockets = Some(Vec::new());
    host.0.borrow_mut().workers = workers;
    // Half of the storms are on a host without canvases.
    host.0.borrow_mut().draws = policy;
    if policy {
        host.0.borrow_mut().policy = true;
        let doc = lean_dom::parse_html(PAGE.as_bytes(), None);
        js.replace_document(doc, "https://example.com:8080/a")
            .unwrap();
    }
    js.eval(before, "before.js").unwrap();
    js.eval(include_str!("fuzz.js"), "fuzz.js").unwrap();
    let mut asked = 0;
    for seed in seeds {
        let result = run(&mut js, &format!("fuzz({seed}, {steps})"));
        // Seen if the process dies, with `--nocapture`.
        println!("seed {seed}: calls, exceptions, functions: {result}");
        assert!(!result.starts_with('!'), "seed {seed}: {result}");
        host.0.borrow_mut().now += 50.0;
        js.run_until_idle(Duration::from_secs(2));
        js.run_animation_frame();
        for request in js.take_resource_requests() {
            js.resource_done(request.node, seed % 2 == 0);
        }
        for module in js.take_module_requests() {
            js.complete_module(&module, Err("no".into()));
        }
        let fetches = std::mem::take(&mut host.0.borrow_mut().fetches);
        for f in fetches {
            if f.id % 3 == 0 {
                js.complete_fetch(f.id, Err("no".into()));
                continue;
            }
            let response = FetchResponse {
                status: 200,
                url: f.url,
                headers: vec![("content-type".into(), "text/event-stream".into())],
                body: b"data: 1\n\n".to_vec(),
            };
            js.begin_response(f.id, response);
            js.response_data(f.id, b"data: 2\r".to_vec());
            if f.id % 3 == 1 {
                js.end_response(f.id, Err("no".into()));
            }
        }
        let sockets = host.0.borrow().sockets.clone().unwrap();
        for (i, &id) in sockets.iter().rev().take(20).enumerate() {
            match (i as u32 + seed) % 6 {
                0 | 1 => js.socket_opened(id, "", ""),
                2 => drop(js.socket_message(id, SocketMessage::Text("t".into()))),
                3 => drop(js.socket_message(id, SocketMessage::Binary(vec![1; 9]))),
                4 => js.socket_sent(id, 1),
                _ => js.socket_failed(id, "no"),
            }
        }
        let scripts = std::mem::take(&mut host.0.borrow_mut().scripts);
        asked += scripts.len();
        for request in scripts {
            let source = WorkerSource {
                mime: String::new(),
                url: request.url.clone(),
                source: ECHO.to_owned(),
                allow_eval: seed % 2 == 0,
            };
            let failed = request.id % 5 == 0;
            js.complete_worker_script(request.id, (!failed).then_some(source).ok_or("no".into()));
        }
        // Those in an endless loop make room for new ones.
        if seed % 8 == 0 {
            js.workers().iter().for_each(WorkerHandle::terminate);
        }
        js.take_mutations();
        if seed % 4 == 0 {
            js.collect_garbage();
        }
        println!("  {} nodes", check_tree(&js));
    }
    assert_eq!(workers, asked > 0);
    if policy {
        let doc = lean_dom::parse_html(b"", None);
        assert!(host.0.borrow().canvases.len() <= 100);
        js.replace_document(doc, "about:blank").unwrap();
        assert!(host.0.borrow().canvases.is_empty());
    }
}

#[test]
fn hostile_calls_with_workers() {
    storm_with(false, true, "", 100..140, 5_000);
}

#[test]
fn every_member_survives_hostile_calls() {
    storm(false, "", 1..60, 5_000);
}

#[test]
fn every_member_survives_with_a_policy() {
    storm(true, "", 200..230, 5_000);
}

#[test]
fn every_member_survives_changed_builtins() {
    // The prelude's own code runs into these.
    storm(
        false,
        "for (const [holder, names] of [
           [String.prototype, ['split', 'slice', 'toLowerCase', 'startsWith', 'replace', 'trim', 'includes']],
           [Array.prototype, ['push', 'map', 'filter', 'join', 'indexOf', 'includes', 'slice', Symbol.iterator]],
           [Map.prototype, ['get', 'set', 'has']], [Set.prototype, ['add', 'has']],
           [Object, ['entries', 'keys', 'defineProperty', 'assign', 'getOwnPropertyDescriptor']],
           [Promise.prototype, ['then']], [Function.prototype, ['call', 'apply', 'bind']]]) {
           for (const name of names) {
             const old = holder[name];
             let inside = false;
             Object.defineProperty(holder, name, { configurable: true, writable: true, value(...args) {
               if (!inside) {
                 inside = true;
                 try {
                   const e = document.createElement('section'); e.innerHTML = '<video></video><td>'; e.cloneNode(true);
                   document.body?.append(e); e.remove(); void e.firstChild?.nodeName;
                 } catch {} finally { inside = false; }
               }
               return Reflect.apply(old, this, args);
             } });
           }
         }",
        100..106,
        2_000,
    );
}

#[test]
fn interfaces_are_made_with_nothing_borrowed() {
    // The members of an interface are added when its first element shows up;
    // what the page does meanwhile must not find the document in use.
    let (mut js, host) = page("<video id=v></video><canvas id=c></canvas>");
    js.eval(
        "var calls = 0;
         for (const [holder, name] of [[String.prototype, 'split'], [String.prototype, 'toLowerCase'],
                                       [Object, 'defineProperty'], [Object, 'getOwnPropertyDescriptor'],
                                       [Object, 'entries'], [Array.prototype, Symbol.iterator]]) {
           const old = holder[name];
           holder[name] = function (...args) {
             calls++; document.body.append('x'); document.createElement('audio');
             return Reflect.apply(old, this, args);
           };
         }
         Object.defineProperty(Object.prototype, 'get', { get() { calls++; document.createElement('meter'); }, set() {} });
         for (const t of ['video', 'canvas', 'td', 'dialog', 'progress', 'details', 'select', 'marquee'])
           document.createElement(t).title;
         document.querySelectorAll('*').length; document.getElementById('v').src; document.links;",
        "a",
    )
    .unwrap();
    assert!(
        host.0.borrow().errors.is_empty(),
        "{:?}",
        host.0.borrow().errors
    );
    assert_eq!(
        run(
            &mut js,
            "document.getElementById('v') instanceof HTMLVideoElement"
        ),
        "true"
    );
}

#[test]
fn removed_and_freed_nodes_are_harmless() {
    let (mut js, _) = page(PAGE);
    js.eval(
        "var kept = document.getElementById('i'), child = kept.firstChild, list = kept.childNodes, all = kept.getElementsByTagName('p');
         kept.remove(); kept.innerHTML = '';
         class X extends HTMLElement { connectedCallback() { this.parentNode?.replaceChildren(); this.remove(); } }
         customElements.define('x-fuzz', X);
         const s = document.createElement('script');
         s.textContent = 'document.currentScript.remove(); document.body.replaceChildren(); \
                          for (let i = 0; i < 1000; i++) document.createElement(\"i\"); \
                          var after = document.currentScript?.tagName';
         document.body.append(s);",
        "a",
    )
    .unwrap();
    js.collect_garbage();
    js.eval(
        "for (let i = 0; i < 1000; i++) document.body.append(document.createElement('u'))",
        "a",
    )
    .unwrap();
    assert_eq!(
        run(
            &mut js,
            "[child.data, list.length, all.length, after].join()"
        ),
        "x,0,0,SCRIPT"
    );
    // The embedder may remove what script holds.
    let node = js.with_document(|d| d.descendants(d.root()).nth(4).unwrap());
    js.eval("var held = document.body.lastChild", "a").unwrap();
    js.remove_node(node);
    js.resource_done(node, true);
    js.dispatch_event(node, "click", true);
    js.collect_garbage();
    check_tree(&js);
}
