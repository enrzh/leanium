//! What WebAssembly and buffers that grow take counts for the page like its
//! other array buffers.
#![cfg(unix)]
mod common;

use common::{check, page_with};
use lean_js::{JsConfig, JsRuntime};

/// A page that may have 64 MB.
fn small() -> JsRuntime {
    let config = JsConfig {
        max_array_buffers: 64 << 20,
        ..JsConfig::default()
    };
    page_with(config, "").0
}

const TRY: &str = "attempt = (f) => { try { f(); return 'ok' } catch (e) { return e.name } };";

#[test]
fn memories_have_a_limit_together() {
    let mut js = small();
    js.eval(TRY, "").unwrap();
    // 10 MB each.
    let fill = "all = []; for (let i = 0; i < 20; i++) attempt(() => all.push(new WebAssembly.Memory({ initial: 160 }))); all.length";
    for _ in 0..3 {
        check(&mut js, &[
            (fill, "6"),
            ("attempt(() => new ArrayBuffer(1e7))", "RangeError"),
            // What nobody needs any more makes room.
            ("all = null; attempt(() => { new WebAssembly.Memory({ initial: 800 }) })", "ok"),
        ]);
    }
}

#[test]
fn a_memory_grows_as_far_as_there_is_room() {
    let mut js = small();
    js.eval(TRY, "").unwrap();
    check(&mut js, &[
        ("m = new WebAssembly.Memory({ initial: 1 }); m.grow(100)", "1"),
        ("attempt(() => m.grow(2000))", "RangeError"),
        ("m.buffer.byteLength / 65536", "101"),
        ("m.grow(100)", "101"),
        // More than this page may have.
        ("attempt(() => new WebAssembly.Memory({ initial: 8193 })) !== 'ok'", "true"),
        ("attempt(() => new WebAssembly.Memory({ initial: 1, maximum: 65536 }))", "ok"),
    ]);
}

#[test]
fn buffers_that_grow_count() {
    let mut js = small();
    js.eval(TRY, "").unwrap();
    check(&mut js, &[
        ("b = new ArrayBuffer(1, { maxByteLength: 2e8 }); attempt(() => b.resize(1e8))", "RangeError"),
        ("attempt(() => b.resize(5e7))", "ok"),
        ("attempt(() => new ArrayBuffer(3e7))", "RangeError"),
        ("b.resize(1e6); attempt(() => new ArrayBuffer(3e7))", "ok"),
    ]);
}

#[test]
fn large_memory_grows_only_within_the_shared_budget() {
    let config = JsConfig { max_array_buffers: 1 << 30, ..JsConfig::default() };
    let mut js = page_with(config, "").0;
    js.eval(TRY, "").unwrap();
    // Reserve without touching the pages.
    check(&mut js, &[
        ("m = new WebAssembly.Memory({initial:1, maximum:65536}); m.grow(12287)", "1"),
        ("m.grow(4096)", "12288"),
        ("m.buffer.byteLength", "1073741824"),
        ("attempt(() => m.grow(1))", "RangeError"),
        ("attempt(() => new ArrayBuffer(65536))", "RangeError"),
    ]);
}
