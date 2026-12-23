//! What a frame costs. One test, so that nothing else in the process moves the
//! numbers.
mod common;
use common::*;
use lean_js::{FrameId, FrameInit};

const COUNT: usize = 400;

#[test]
fn frames_are_cheap() {
    let (mut js, _) = page(&"<iframe></iframe>".repeat(COUNT));
    run(&mut js, "frames.length");
    let elements: Vec<_> = js.with_document(|d| {
        let all = d.descendants(d.root());
        all.filter(|&n| d.tag_name(n) == Some("iframe")).collect()
    });
    let measure = |js: &mut lean_js::JsRuntime| {
        js.collect_garbage();
        let m = js.memory_usage();
        (
            lean_sys::memory().footprint_bytes.unwrap_or(0) as isize,
            m.heap_used as isize,
            m.contexts,
        )
    };
    let empty = measure(&mut js);
    let mut ids = Vec::new();
    for &element in &elements {
        let doc = lean_dom::parse_html(b"<!doctype html><title>x</title><p>hello", None);
        let init = FrameInit::new(Box::new(TestHost::default()), doc, "https://ads.example/x");
        ids.push(js.create_frame(FrameId::MAIN, element, init).unwrap());
    }
    let bare = measure(&mut js);
    for &id in &ids {
        js.in_frame(id, |js| run(js, "document.querySelector('p').textContent = 'b'; setTimeout(() => 1)"));
    }
    let used = measure(&mut js);
    let per = |a: (isize, isize, usize), b: (isize, isize, usize)| {
        (
            (b.0 - a.0) / 1024 / COUNT as isize,
            (b.1 - a.1) / 1024 / COUNT as isize,
        )
    };
    let (without, with) = (per(empty, bare), per(bare, used));
    println!("KB per frame, footprint and V8 heap: without script {without:?}, script adds {with:?}");
    assert_eq!((bare.2, used.2), (empty.2, empty.2 + COUNT));
    assert!(without.0 <= 60 && without.1 <= 1, "{without:?}");
    assert!(with.0 <= 700 && with.1 <= 400, "{with:?}");
    for id in ids {
        js.drop_frame(id);
    }
    let after = measure(&mut js);
    let left = per(empty, after);
    println!("left per frame: {left:?}, contexts {}", after.2);
    assert_eq!(after.2, 1);
    assert!(left.1 <= 8, "{left:?}");
}
