//! The embedded startup snapshots: current, used, and invisible to scripts.
mod common;
use common::*;
use lean_js::{snapshot_staleness, JsConfig, JsMode, SnapshotStaleness};

#[test]
fn snapshot_is_current() {
    // Not a failure of the engine: the sources changed after the snapshots
    // were made, and runtimes fall back to building their context the slow way.
    for mode in [JsMode::Jit, JsMode::Jitless] {
        assert_eq!(
            snapshot_staleness(mode),
            SnapshotStaleness::Current,
            "run `cargo run --release -p lean_js --example snapshot` and rebuild"
        );
    }
}

fn snapshots_wanted() -> bool {
    std::env::var_os("LEAN_JS_SNAPSHOT").is_none_or(|v| v != "0")
}

#[test]
fn runtimes_start_from_the_snapshot() {
    let (js, _) = page("");
    assert_eq!(js.uses_snapshot(), snapshots_wanted());
    let (small, _) = page_with(JsConfig::small(), "");
    assert_eq!(small.uses_snapshot(), snapshots_wanted());
}

#[test]
fn runtimes_from_one_snapshot_are_independent() {
    let config = |ua: &str, w: u32| JsConfig {
        user_agent: ua.to_owned(),
        viewport: (w, 500),
        device_pixel_ratio: 2.0,
        ..JsConfig::default()
    };
    let (mut a, _) = page_with(config("A/1", 800), "<p id=x>a</p>");
    let (mut b, _) = page_with(config("B/2", 1000), "<p id=x>b</p>");
    check(
        &mut a,
        &[
            (
                "navigator.userAgent + innerWidth + devicePixelRatio",
                "A/18002",
            ),
            (
                "globalThis.leak = 1; document.getElementById('x').textContent",
                "a",
            ),
            (
                "location.origin + origin + screen.width + visualViewport.width",
                "https://example.com:8080https://example.com:8080800800",
            ),
            ("localStorage.setItem('k', 'v'); localStorage.length", "1"),
        ],
    );
    check(
        &mut b,
        &[
            (
                "navigator.userAgent + innerWidth + document.documentElement.clientWidth",
                "B/210001000",
            ),
            ("typeof leak + localStorage.length", "undefined0"),
            ("document.getElementById('x').textContent", "b"),
        ],
    );
    for (system, platform) in [("Macintosh", "MacIntel"), ("Macintosh; Intel Mac OS X 10_15_7", "MacIntel"), ("Windows NT 10.0; Win64; x64", "Win32"), ("X11; Linux x86_64", "Linux x86_64"), ("compatible", "")] {
        let (mut js, _) = page_with(config(&format!("Mozilla/5.0 ({system})"), 800), "");
        check(&mut js, &[("navigator.platform + typeof navigator.userAgentData", &format!("{platform}undefined"))]);
    }
    let first = run(&mut a, "Math.random()");
    let second = run(&mut b, "Math.random()");
    assert_ne!(first, second, "Math.random must not repeat across runtimes");
    // Timestamps are taken per runtime.
    let t1: f64 = run(&mut a, "performance.timeOrigin").parse().unwrap();
    assert!(t1 > 1.7e12, "{t1}");
}

#[test]
fn replacing_the_document_keeps_working() {
    let (mut js, _) = page("<p id=x>1</p>");
    check(
        &mut js,
        &[("document.getElementById('x').textContent", "1")],
    );
    let doc = lean_dom::parse_html(b"<p id=y>2</p>", None);
    js.replace_document(doc, "https://example.org/z").unwrap();
    check(
        &mut js,
        &[
            ("document.getElementById('x')", "null"),
            (
                "document.getElementById('y').textContent + location.host",
                "2example.org",
            ),
            (
                "document.createElement('div') instanceof HTMLElement",
                "true",
            ),
        ],
    );
}

#[test]
fn collections_and_interfaces_come_from_the_snapshot() {
    let (mut js, _) = page("<ul id=l><li>1<li>2<li>3</ul>");
    check(
        &mut js,
        &[
            ("l.children.length + l.childNodes[1].tagName", "3LI"),
            ("document.all instanceof HTMLAllCollection && document.all == null && document.all('l') === l && document.all.item(0) === document.documentElement", "true"),
            ("l.children[0] instanceof HTMLLIElement", "true"),
            (
                "Object.getPrototypeOf(HTMLLIElement.prototype) === HTMLElement.prototype",
                "true",
            ),
            ("document.body.firstElementChild === l", "true"),
            ("typeof WebAssembly", "object"),
        ],
    );
}
