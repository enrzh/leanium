//! Jitless mode and the stack size need their own process, as V8 flags are
//! process-wide.
mod common;
use common::*;
use lean_js::{ConsoleHost, JsConfig, JsErrorKind, JsMode, JsRuntime};

#[test]
fn jitless_runs_and_modes_do_not_mix() {
    let config = JsConfig {
        mode: JsMode::Jitless,
        stack_size: Some(200 << 10),
        ..JsConfig::small()
    };
    let (mut js, _) = page_with(config, "<p id=x>1</p>");
    check(
        &mut js,
        &[
            (
                "let s = 0; for (let i = 0; i < 1e5; i++) s += i; s",
                "4999950000",
            ),
            ("document.querySelector('#x').textContent", "1"),
            ("/a+b/.test('caab')", "true"),
            ("typeof WebAssembly", "undefined"),
            ("typeof document.all === 'undefined' && !document.all && document.all !== undefined && document.all('x') === document.all[3]", "true"),
        ],
    );
    // V8's default of 984 KB allows more than 10,000 such frames.
    let r = run(&mut js, "let d = 0; (function f() { d++; f() })()");
    assert!(r.contains("Maximum call stack"), "{r}");
    let depth: f64 = run(&mut js, "d").parse().unwrap();
    assert!((500.0..4000.0).contains(&depth), "{depth}");

    let other = JsRuntime::new(
        JsConfig::default(),
        Box::new(ConsoleHost),
        lean_dom::Document::new(),
        "about:blank",
    );
    assert_eq!(other.unwrap_err().kind, JsErrorKind::Config);
}
