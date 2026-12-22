//! Virtual time: a host that jumps from timer to timer.
mod common;
use common::*;
use std::time::Duration;

use lean_js::{IdleState, JsConfig, JsRuntime};

const BUDGET: Duration = Duration::from_secs(20);

fn page_at(unix_origin: Option<f64>) -> (JsRuntime, TestHost) {
    let host = TestHost::default();
    host.0.borrow_mut().unix_origin = unix_origin;
    host.0.borrow_mut().now = 1000.0;
    let doc = lean_dom::parse_html(b"<p>", None);
    (
        JsRuntime::new(
            JsConfig::default(),
            Box::new(host.clone()),
            doc,
            "https://a.b/",
        )
        .unwrap(),
        host,
    )
}

#[test]
fn timers_run_without_waiting() {
    let (mut js, host) = page_at(Some(1e12));
    assert_eq!(js.next_timer_due(), None);
    run(
        &mut js,
        "var log = []; const at = (n) => () => log.push(n + '@' + performance.now() + '/' + (Date.now() - 1e12) + '/' + (new Date() - 1e12));
         setTimeout(at('c'), 60000.3); setTimeout(at('a'), 5); setTimeout(() => { at('b')(); setTimeout(at('d'), 100000); }, 5000)",
    );
    assert_eq!(js.next_timer_due(), Some(1005.0));
    assert_eq!(
        js.run_until_idle(BUDGET),
        IdleState::WaitingForTimer { due_in_ms: 5.0 }
    );
    let mut jumps = 0;
    while let Some(due) = js.next_timer_due().filter(|&due| due < 100_000.0) {
        js.run_timers_at(due, BUDGET);
        assert!(js.now() >= due);
        jumps += 1;
    }
    assert_eq!(jumps, 3);
    assert_eq!(
        run(&mut js, "log.join()"),
        "a@5/1005/1005,b@5000/6000/6000,c@60000.3/61000/61000"
    );
    // The host's clock goes on from there, and time never goes back.
    host.0.borrow_mut().now += 10.0;
    js.run_timers_at(5.0, BUDGET);
    assert_eq!(run(&mut js, "performance.now()"), "60010.3");
    // Animation frames too.
    run(
        &mut js,
        "requestAnimationFrame((t) => log.push(t === performance.now()))",
    );
    js.run_animation_frame();
    assert_eq!(run(&mut js, "log.at(-1)"), "true");
    assert_eq!(
        run(&mut js, "new Event('x').timeStamp === performance.now()"),
        "true"
    );
}

#[test]
fn tasks_are_due_at_once() {
    let (mut js, _) = page_at(None);
    run(&mut js, "var n = 0; const { port1, port2 } = new MessageChannel(); port1.onmessage = () => n++; port2.postMessage(1)");
    assert_eq!(js.next_timer_due(), Some(js.now()));
    js.run_timers_at(js.now(), BUDGET);
    assert_eq!(run(&mut js, "n"), "1");
}

/// The clock stands still, but the time that callbacks take is bounded.
#[test]
fn a_flood_ends_with_the_budget() {
    let (mut js, _) = page_at(None);
    run(&mut js, "const channel = new MessageChannel(); channel.port1.onmessage = () => channel.port2.postMessage(1); channel.port2.postMessage(1); \
                  setInterval(() => {}, 0)");
    for _ in 0..3 {
        js.run_timers_at(js.next_timer_due().unwrap(), Duration::from_millis(20));
    }
}

#[test]
fn date_follows_the_clock_if_the_host_wants_it() {
    let (mut js, host) = page_at(Some(1e12 - 1000.0));
    check(
        &mut js,
        &[
            ("[Date.now(), +new Date(), new Date().getTime(), performance.timeOrigin].join()", "1000000000000,1000000000000,1000000000000,1000000000000"),
            ("[new Date(5) - 0, new Date(2001, 8, 9).getFullYear(), Date.UTC(1970, 0, 1), Date.parse('1970-01-01T00:00:01Z'), Date.length, Date.name].join()", "5,2001,0,1000,7,Date"),
            ("[new Date() instanceof Date, new Date().constructor === Date, typeof Date(), Date() === new Date().toString(), structuredClone(new Date(7)) - 0].join()", "true,true,string,true,7"),
            ("class Day extends Date { next() { return +this + 1; } } const day = new Day(); [day.next(), day instanceof Day, day instanceof Date].join()", "1000000000001,true,true"),
            ("/native code/.test(Function.prototype.toString.call(Date))", "true"),
        ],
    );
    host.0.borrow_mut().now += 1500.0;
    assert_eq!(run(&mut js, "Date.now()"), "1000000001500");
    // A new document has its own origin.
    js.replace_document(lean_dom::parse_html(b"<p>", None), "https://a.b/2")
        .unwrap();
    assert_eq!(
        run(
            &mut js,
            "[performance.now(), performance.timeOrigin, Date.now()].join()"
        ),
        "0,1000000001500,1000000001500"
    );

    let (mut js, _) = page_at(None);
    assert_eq!(
        run(
            &mut js,
            "Date.now() > 1.6e12 && Math.abs(new Date() - Date.now()) < 1000"
        ),
        "true"
    );
}
