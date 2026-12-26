//! Evaluation, errors, the event loop and the runtime's lifecycle.
mod common;
use std::time::Duration;

use common::*;
use lean_js::{FetchResponse, IdleState, JsConfig, JsErrorKind, JsValue, LogLevel};

const LONG: Duration = Duration::from_secs(5);

/// `interactive` comes with the end of parsing, before deferred scripts, and is
/// told once.
#[test]
fn ready_state_follows_the_parser() {
    let watch = "var seen = [document.readyState]; document.onreadystatechange = () => seen.push(document.readyState); document.addEventListener('DOMContentLoaded', () => seen.push('content')); onload = () => seen.push('load')";
    for parser in [true, false] {
        let (mut js, _) = page("<script></script>");
        if parser {
            js.begin_parsing();
        }
        run(&mut js, watch);
        assert_eq!(run(&mut js, "seen.join()"), "loading");
        if parser {
            js.end_parsing();
        } else {
            js.fire_interactive();
        }
        // A deferred script.
        run(&mut js, "seen.push('script')");
        js.fire_interactive();
        js.fire_dom_content_loaded();
        js.fire_load();
        assert_eq!(
            run(&mut js, "seen.join()"),
            "loading,interactive,script,content,complete,load"
        );
    }
    // The old way.
    let (mut js, _) = page("");
    run(&mut js, watch);
    js.fire_dom_content_loaded();
    assert_eq!(run(&mut js, "seen.join()"), "loading,interactive,content");
}

#[test]
fn values_and_errors() {
    let (mut js, _) = page("");
    assert_eq!(js.eval("1 + 1", "a").unwrap(), JsValue::Number(2.0));
    assert_eq!(
        js.eval("'\u{e4}\u{1F600}'", "a").unwrap(),
        JsValue::String("ä😀".into())
    );
    assert_eq!(js.eval("null", "a").unwrap(), JsValue::Null);
    assert_eq!(js.eval("var x = 5", "a").unwrap(), JsValue::Undefined);
    assert_eq!(js.eval("x === 5", "a").unwrap(), JsValue::Bool(true));

    let e = js.eval("let a = 1;\n  a b", "bad.js").unwrap_err();
    assert_eq!((e.kind, e.line, e.column), (JsErrorKind::Compile, 2, 5));
    let e = js
        .eval("function f() {\n  null.x;\n}\nf()", "throws.js")
        .unwrap_err();
    assert_eq!(e.kind, JsErrorKind::Exception);
    assert_eq!((e.url.as_str(), e.line, e.column), ("throws.js", 2, 8));
    assert!(e.message.contains("TypeError"), "{}", e.message);
    assert!(e.stack.contains("at f (throws.js:2:8)"), "{}", e.stack);
    // Things that are hostile to error reporting.
    for bad in [
        "throw undefined",
        "throw { toString() { throw 1 } }",
        "throw Object.create(null)",
        "(function f() { f() })()",
        "const e = new Error('x'); Object.defineProperty(e, 'stack', { get() { throw 2 } }); throw e",
    ] {
        assert!(js.eval(bad, "a").is_err());
    }
    assert_eq!(run(&mut js, "'fine'"), "fine");
}

#[test]
fn timers_follow_the_host_clock() {
    let (mut js, host) = page("");
    js.eval(
        "var log = [];
         setTimeout((a, b) => log.push('t20' + a + b), 20, 'x', 'y');
         setTimeout(() => { log.push('t0'); queueMicrotask(() => log.push('micro')); }, 0);
         setTimeout(() => log.push('t0b'));
         const gone = setTimeout(() => log.push('never'), 5);
         clearTimeout(gone);
         let n = 0;
         const iv = setInterval(() => { log.push('i' + ++n); if (n === 3) clearInterval(iv); }, 10);
         setTimeout('log.push(\"string\")', 21);
         Promise.resolve().then(() => log.push('first'));",
        "a",
    )
    .unwrap();
    assert_eq!(
        js.run_until_idle(LONG),
        IdleState::WaitingForTimer { due_in_ms: 10.0 }
    );
    check(&mut js, &[("log.join()", "first,t0,micro,t0b")]);
    for t in [10.0, 20.0, 30.0] {
        host.0.borrow_mut().now = t;
        js.run_until_idle(LONG);
    }
    check(&mut js, &[("log.slice(4).join()", "i1,t20xy,i2,string,i3")]);
    assert!(!js.has_pending_timers());
    assert_eq!(js.run_until_idle(LONG), IdleState::Idle);
}

#[test]
fn nested_zero_timers_are_clamped() {
    let (mut js, _) = page("");
    js.eval("var n = 0; (function f() { n++; setTimeout(f, 0) })()", "a")
        .unwrap();
    // The clock stands still, so only the unclamped levels run.
    assert_eq!(
        js.run_until_idle(LONG),
        IdleState::WaitingForTimer { due_in_ms: 4.0 }
    );
    check(&mut js, &[("n", "6")]);
}

#[test]
fn animation_frames() {
    let (mut js, host) = page("");
    js.eval(
        "var log = [], second;
         requestAnimationFrame((t) => { log.push(t); cancelAnimationFrame(second);
           requestAnimationFrame(() => log.push('next')); });
         second = requestAnimationFrame(() => log.push('cancelled'));",
        "a",
    )
    .unwrap();
    assert!(js.wants_animation_frame());
    host.0.borrow_mut().now = 16.5;
    js.run_animation_frame();
    check(&mut js, &[("log.join()", "16.5")]);
    js.run_animation_frame();
    check(&mut js, &[("log.join()", "16.5,next")]);
    assert!(!js.wants_animation_frame());
}

#[test]
fn uncaught_errors_reach_the_host() {
    let (mut js, host) = page("");
    js.eval(
        "setTimeout(() => { throw new Error('in timer') });
         Promise.reject(new Error('rejected'));
         const late = Promise.reject(1); late.catch(() => {});",
        "a.js",
    )
    .unwrap();
    js.run_until_idle(LONG);
    let messages: Vec<_> = host
        .0
        .borrow()
        .errors
        .iter()
        .map(|e| e.message.clone())
        .collect();
    assert_eq!(
        messages,
        [
            "Uncaught (in promise) Error: rejected",
            "Uncaught Error: in timer"
        ]
    );
}

#[test]
fn console_formats_values() {
    let (mut js, host) = page("<p id=a>x</p>");
    js.eval(
        "console.log('a', 1, { b: [2] }, null, undefined, Symbol('s'));
         console.warn(document.getElementById('a')); console.error(); console.info(1n);",
        "a",
    )
    .unwrap();
    let host = host.0.borrow();
    assert_eq!(
        host.log[0],
        (
            LogLevel::Log,
            "a 1 {\"b\":[2]} null undefined Symbol(s)".into()
        )
    );
    assert_eq!(host.log[1], (LogLevel::Warn, "<p id=\"a\"></p>".into()));
    assert_eq!(host.log[2].0, LogLevel::Error);
    assert_eq!(host.log[3], (LogLevel::Info, "1".into()));
}

#[test]
fn runaway_scripts_can_be_interrupted() {
    let (mut js, host) = page("");
    for source in [
        "for (;;) {}",
        "Promise.resolve().then(() => { for (;;) {} })",
    ] {
        let handle = js.interrupt_handle();
        let thread = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            handle.interrupt()
        });
        let result = js.eval(source, "a");
        assert!(thread.join().unwrap());
        let kind = match result {
            Err(e) => e.kind,
            Ok(_) => host.0.borrow_mut().errors.pop().unwrap().kind,
        };
        assert_eq!(kind, JsErrorKind::Terminated);
        assert_eq!(run(&mut js, "1 + 1"), "2");
    }
}

#[test]
fn heap_limit_stops_the_script_not_the_process() {
    let config = JsConfig {
        max_old_space: Some(32 << 20),
        semi_space: Some(1 << 20),
        ..JsConfig::default()
    };
    let (mut js, _) = page_with(config, "");
    for _ in 0..2 {
        let e = js
            .eval(
                "{ const a = []; for (;;) a.push(new Array(100).fill({})) }",
                "a",
            )
            .unwrap_err();
        assert_eq!(e.kind, JsErrorKind::OutOfMemory);
        assert_eq!(run(&mut js, "'still here'"), "still here");
    }
}

#[test]
fn several_runtimes_share_a_thread() {
    let (mut a, _) = page("<p>a</p>");
    let (mut b, _) = page("<p>b</p>");
    for _ in 0..3 {
        assert_eq!(run(&mut a, "document.querySelector('p').textContent"), "a");
        assert_eq!(run(&mut b, "document.querySelector('p').textContent"), "b");
    }
    drop(a);
    assert_eq!(run(&mut b, "document.querySelector('p').textContent"), "b");
}

#[test]
fn replacing_the_document() {
    let (mut js, _) = page("<p>old</p>");
    js.eval(
        "var kept = document.querySelector('p'); setTimeout(() => {}, 9)",
        "a",
    )
    .unwrap();
    let old = js
        .replace_document(lean_dom::parse_html(b"<b>new</b>", None), "https://b.test/")
        .unwrap();
    assert!(old.text_content(old.root()).contains("old"));
    assert!(!js.has_pending_timers());
    check(
        &mut js,
        &[
            ("typeof kept", "undefined"),
            ("document.body.textContent", "new"),
            ("location.host", "b.test"),
        ],
    );
}

#[test]
fn fetch_goes_through_the_host() {
    let (mut js, host) = page("");
    js.eval("var r; fetch('/x').catch(e => r = e.message)", "a")
        .unwrap();
    check(&mut js, &[("r", "Failed to fetch: offline")]);
    host.0.borrow_mut().online = true;
    js.eval(
        "fetch('/data', { method: 'post', headers: { A: 'b' }, body: 'hi' })
           .then(async (x) => { r = [x.ok, x.status, x.headers.get('content-type'), (await x.json()).k].join() });
         fetch('/bad').catch(e => window.bad = e.message)",
        "a",
    )
    .unwrap();
    let requests = std::mem::take(&mut host.0.borrow_mut().fetches);
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].headers[0], ("a".to_owned(), "b".to_owned()));
    assert_eq!(requests[0].body.as_deref(), Some("hi"));
    js.complete_fetch(
        requests[0].id,
        Ok(FetchResponse {
            status: 200,
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: br#"{"k":"v"}"#.to_vec(),
            ..Default::default()
        }),
    );
    js.complete_fetch(requests[1].id, Err("refused".into()));
    js.complete_fetch(999, Err("unknown".into()));
    assert_eq!(js.run_until_idle(LONG), IdleState::Idle);
    check(
        &mut js,
        &[
            ("r", "true,200,application/json,v"),
            ("bad", "Failed to fetch: refused"),
        ],
    );
}

#[test]
fn page_environment() {
    let (mut js, host) = page("");
    host.0.borrow_mut().now = 12.5;
    check(
        &mut js,
        &[
            ("window === globalThis && self === window && window.document === document", "true"),
            ("window instanceof EventTarget", "true"),
            ("performance.now()", "12.5"),
            ("navigator.language", "en-US"),
            ("navigator.languages.join() + (navigator.languages === navigator.languages) + Object.isFrozen(navigator.languages)", "en-UStruetrue"),
            ("navigator.userAgent.includes('Leanium')", "true"),
            ("location.href", "https://example.com:8080/a/b?q=1#top"),
            (
                "[location.protocol, location.host, location.hostname, location.port, location.pathname, location.search, location.hash, location.origin].join(' ')",
                "https: example.com:8080 example.com 8080 /a/b ?q=1 #top https://example.com:8080",
            ),
            ("`${location}` === document.URL", "true"),
            ("getComputedStyle(document.body).display === ''", "true"),
            ("getComputedStyle(document.body).getPropertyValue('x')", ""),
            ("matchMedia('(min-width: 1px)').matches", "false"),
            ("new MutationObserver(() => {}).observe(document, { childList: true })", "undefined"),
            ("new IntersectionObserver(() => {}).takeRecords().length", "0"),
            ("new ResizeObserver(() => {}).disconnect()", "undefined"),
            ("typeof XMLHttpRequest", "function"),
            ("localStorage.setItem('a', 1); localStorage.getItem('a') + localStorage.length", "11"),
            ("sessionStorage.getItem('a')", "null"),
            ("try { localStorage.setItem('b', 'x'.repeat(6e6)) } catch (e) { e.name }", "QuotaExceededError"),
            ("localStorage.clear(); localStorage.key(0)", "null"),
        ],
    );
}
