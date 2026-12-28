//! What pages learn about their loading and about idle time.
#[macro_use]
mod common;
use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use common::{check, page, run};
use lean_js::{JsConfig, JsError, JsHost, JsRuntime, LogLevel, PerformanceRecord, RequestTiming};

#[derive(Clone)]
struct Host {
    now: Rc<Cell<f64>>,
    idle: Rc<Cell<f64>>,
}

impl JsHost for Host {
    no_trusted_types!();
    fn log(&mut self, _: LogLevel, _: &str) {}
    fn uncaught(&mut self, error: &JsError) {
        panic!("{error}");
    }
    fn now(&mut self) -> f64 {
        self.now.get()
    }
    fn idle_time(&mut self) -> f64 {
        self.idle.get()
    }
    fn reports_performance(&mut self) -> bool {
        true
    }
}

fn start() -> (JsRuntime, Host) {
    let host = Host {
        now: Rc::new(Cell::new(1000.0)),
        idle: Rc::new(Cell::new(20.0)),
    };
    let doc = lean_dom::parse_html(b"<h1 id=h>big</h1>", None);
    let js = JsRuntime::new(
        JsConfig::default(),
        Box::new(host.clone()),
        doc,
        "https://a.b/",
    )
    .unwrap();
    assert!(js.uses_snapshot());
    (js, host)
}

fn idle(js: &mut JsRuntime) {
    js.run_until_idle(Duration::ZERO);
}

#[test]
fn entries_of_loading() {
    let (mut js, host) = start();
    js.record_performance(PerformanceRecord::Navigation(RequestTiming {
        url: "https://a.b/".into(),
        start: 900.0,
        request_start: 910.0,
        response_start: 950.0,
        response_end: 990.0,
        status: 200,
        transfer_size: 500,
        detailed: true,
        ..Default::default()
    }));
    check(
        &mut js,
        &[
            ("performance.now()", "100"),
            ("var n = performance.getEntriesByType('navigation')[0]; [n.name, n.responseStart, n.responseEnd, n.loadEventEnd, n.type, n instanceof PerformanceNavigationTiming, n instanceof PerformanceEntry].join()", "https://a.b/,50,90,0,navigate,true,true"),
            ("!Object.hasOwn(n, 'loadEventEnd') && Object.getOwnPropertyDescriptor(PerformanceResourceTiming.prototype, 'responseStatus').get.call(n) === 200", "true"),
            ("performance.timing.responseStart - performance.timing.navigationStart", "50"),
            ("PerformanceObserver.supportedEntryTypes.join()", "largest-contentful-paint,mark,measure,navigation,paint,resource"),
            ("var log = []; new PerformanceObserver((l) => log.push(...l.getEntries().map((e) => e.entryType + ':' + e.name + '@' + e.startTime + '+' + e.duration))).observe({ entryTypes: ['navigation', 'resource', 'paint', 'largest-contentful-paint'] }); 0", "0"),
        ],
    );
    host.now.set(1100.0);
    js.fire_dom_content_loaded();
    host.now.set(1200.0);
    js.fire_load();
    js.record_performance(PerformanceRecord::Paint {
        contentful: true,
        at: 1050.0,
    });
    let node = js.with_document(|d| {
        d.descendants(d.root())
            .find(|&n| d.tag_name(n) == Some("h1"))
    });
    js.record_performance(PerformanceRecord::LargestContentfulPaint {
        at: 1060.0,
        node: node.unwrap(),
        size: 77.0,
        url: String::new(),
    });
    js.record_performance(PerformanceRecord::Resource(RequestTiming {
        url: "https://c.d/x.js".into(),
        initiator: "script".into(),
        start: 1000.0,
        response_start: 1010.0,
        response_end: 1020.0,
        status: 200,
        ..Default::default()
    }));
    idle(&mut js);
    check(
        &mut js,
        &[
            ("log.join(' ')", "navigation:https://a.b/@0+300 resource:https://c.d/x.js@100+20 paint:first-contentful-paint@150+0 largest-contentful-paint:@160+0"),
            ("[n.domInteractive, n.domContentLoadedEventStart, n.loadEventStart].join()", "200,200,300"),
            ("performance.timing.loadEventEnd - performance.timing.navigationStart", "300"),
            ("var l = performance.getEntriesByType('largest-contentful-paint')[0]; [l.element === h, l.id, l.size].join()", "true,h,77"),
            ("!Object.hasOwn(l, 'element') && l.toJSON().paintTime === 160 && !('element' in l.toJSON())", "true"),
            ("var paint = performance.getEntriesByType('paint')[0]; !Object.hasOwn(paint, 'paintTime') && paint.paintTime === 150", "true"),
            ("h.remove(); l.element", "null"),
            // Another origin's times stay hidden.
            ("var r = performance.getEntriesByName('https://c.d/x.js')[0]; [r.initiatorType, r.responseStart, r.responseStatus, r.toJSON().responseEnd].join()", "script,0,0,120"),
            ("performance.clearResourceTimings(); performance.getEntriesByType('resource').length", "0"),
        ],
    );
    // No page is filled with them.
    for i in 0..2000 {
        let url = format!("https://a.b/{i}");
        js.record_performance(PerformanceRecord::Resource(RequestTiming {
            url,
            start: f64::NAN,
            ..Default::default()
        }));
        js.record_performance(PerformanceRecord::Paint {
            contentful: false,
            at: f64::INFINITY,
        });
    }
    check(&mut js, &[("performance.getEntries().length", "450")]);
}

#[test]
fn hosts_that_report_nothing() {
    let (mut js, _) = page("");
    js.fire_dom_content_loaded();
    js.fire_load();
    check(
        &mut js,
        &[
            ("PerformanceObserver.supportedEntryTypes.join()", "mark,measure"),
            ("performance.timing.loadEventEnd >= performance.timing.navigationStart && performance.getEntries().length", "0"),
        ],
    );
}

#[test]
fn overdue_idle_callback_even_with_time_available() {
    let (mut js, host) = start();
    run(&mut js, "var result; requestIdleCallback(d => result = [d.didTimeout, d.timeRemaining()], {timeout: 2})");
    host.now.set(host.now.get() + 10.0);
    js.run_until_idle(Duration::from_millis(1));
    assert_eq!(run(&mut js, "result.join()"), "true,0");
}

#[test]
fn idle_callbacks() {
    let (mut js, host) = start();
    run(&mut js, "var log = []; const f = (name) => (d) => log.push(name + d.didTimeout + d.timeRemaining()); requestIdleCallback(f('a')); requestIdleCallback((d) => { f('b')(d); requestIdleCallback(f('late')) }, { timeout: 100 }); cancelIdleCallback(requestIdleCallback(f('c'))); 0");
    idle(&mut js);
    assert_eq!(run(&mut js, "log.join()"), "");
    // Busy: nothing but what cannot wait.
    host.idle.set(0.0);
    let step = |js: &mut JsRuntime, by: f64| {
        host.now.set(host.now.get() + by);
        js.run_until_idle(Duration::from_millis(1));
        run(js, "log.join()")
    };
    assert_eq!(step(&mut js, 20.0), "");
    assert_eq!(step(&mut js, 100.0), "btrue0");
    host.idle.set(1000.0);
    assert_eq!(step(&mut js, 20.0), "btrue0,afalse50,latefalse50");
    assert_eq!(js.next_timer_due(), None);
}

#[test]
fn transfer_and_storage() {
    let (mut js, _) = start();
    run(&mut js, "localStorage.setItem('a', 'xyz'); var log = []; navigator.storage.estimate().then((e) => log.push(e.usage, e.quota > 1e6)); navigator.storage.persist().then((p) => log.push(p)); 0");
    idle(&mut js);
    check(
        &mut js,
        &[
            ("log.join()", "8,true,false"),
            ("navigator.storage === navigator.storage && navigator.storage instanceof StorageManager", "true"),
            ("var b = new ArrayBuffer(8), v = new Uint8Array(b); v[1] = 5; var c = structuredClone({ v, b }, { transfer: [b] }); [b.byteLength, b.detached, v.length, c.v[1], c.v.buffer === c.b, c.b.byteLength].join()", "0,true,0,5,true,8"),
            ("var bad = (f) => { try { return f() } catch (e) { return e.name } }; [bad(() => structuredClone(1, { transfer: [b] })), bad(() => structuredClone(1, { transfer: [c.b, c.b] })), c.b.byteLength, bad(() => structuredClone(1, { transfer: [{}] })), bad(() => structuredClone(1, { transfer: [v] }))].join()", "DataCloneError,DataCloneError,8,DataCloneError,DataCloneError"),
            // What cannot be cloned detaches nothing.
            ("[bad(() => structuredClone({ f() {} }, { transfer: [c.b] })), c.b.byteLength].join()", "DataCloneError,8"),
            ("var m = new MessageChannel(), p = structuredClone({ p: m.port1 }, { transfer: [m.port1] }).p; p.onmessage = (e) => log.push(e.data); m.port2.postMessage('through'); [p instanceof MessagePort, bad(() => structuredClone(m.port2))].join()", "true,DataCloneError"),
        ],
    );
    idle(&mut js);
    assert_eq!(run(&mut js, "log.at(-1)"), "through");
}
