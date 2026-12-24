//! What is in the V8 heap of a page.
//!
//!     cargo run --release -p lean_js --example heap -- [out.heapsnapshot] [page.html] [url]
//!
//! Prints the sizes that [`JsRuntime::memory_usage`] tells and writes a heap
//! snapshot, which the developer tools of a browser open; `.frame` is one with
//! the frames. The page runs its
//! scripts in the document; the default is an empty one.

use lean_js::{ConsoleHost, FrameId, FrameInit, JsConfig, JsRuntime};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let page = args.get(1).map_or_else(
        || b"<!DOCTYPE html><body><iframe></iframe></body>".to_vec(),
        |path| std::fs::read(path).expect("page"),
    );
    let url = args.get(2).map_or("https://example.com/", |s| s);
    let doc = lean_dom::parse_html(&page, None);
    let mut js =
        JsRuntime::new(JsConfig::default(), Box::new(ConsoleHost), doc, url).expect("runtime");
    let print = |what: &str, js: &mut JsRuntime| {
        let m = js.memory_usage();
        let [used, total, physical, bytecode, malloced] =
            [m.heap_used, m.heap_total, m.heap_physical, m.bytecode, m.malloced].map(|b| b >> 10);
        println!("{what}: used {used} KB, total {total}, resident {physical}, bytecode {bytecode}, malloc {malloced}");
        for (name, used, size) in js.heap_spaces().iter().filter(|s| s.2 > 0) {
            println!("    {name}: {} of {} KB", used >> 10, size >> 10);
        }
    };
    print("new", &mut js);
    js.collect_garbage();
    print("after a collection", &mut js);
    if let Some(path) = args.first().filter(|p| *p != "-") {
        std::fs::write(path, js.heap_snapshot()).expect("write");
    }
    let frames: Vec<_> = js.with_document(|d| {
        let all = d.descendants(d.root());
        all.filter(|&n| d.tag_name(n) == Some("iframe")).collect()
    });
    for element in frames {
        let doc = lean_dom::parse_html(b"<!doctype html><p>hello", None);
        let init = FrameInit::new(Box::new(ConsoleHost), doc, url);
        let id = js.create_frame(FrameId::MAIN, element, init).expect("frame");
        js.in_frame(id, |js| js.eval("document.body", "x").expect("script"));
        js.collect_garbage();
        print("with one more frame", &mut js);
        if let Some(path) = args.first().filter(|p| *p != "-") {
            std::fs::write(format!("{path}.frame"), js.heap_snapshot()).expect("write");
        }
    }
}
