//! Service workers as a document sees them. What they do is tested in
//! `lean_shell`, which has the life cycle.

#[macro_use]
#[path = "common/free.rs"]
mod free;

use std::cell::RefCell;
use std::rc::Rc;

use lean_js::{JsConfig, JsHost, JsRuntime, LogLevel, ServiceNote};

#[derive(Clone, Default)]
struct Host {
    offers: bool,
    told: Rc<RefCell<Vec<ServiceNote>>>,
}

impl JsHost for Host {
    no_trusted_types!();
    fn offers_services(&mut self) -> bool {
        self.offers
    }
    fn service(&mut self, note: ServiceNote) -> Result<String, String> {
        self.told.borrow_mut().push(note);
        Ok(String::new())
    }
    fn log(&mut self, _: LogLevel, message: &str) {
        eprintln!("{message}");
    }
}

fn runtime(host: &Host) -> JsRuntime {
    let doc = lean_dom::parse_html(b"<!doctype html>", None);
    JsRuntime::new(JsConfig::default(), Box::new(host.clone()), doc, "https://example.com/dir/").unwrap()
}

fn eval(js: &mut JsRuntime, text: &str) -> String {
    js.eval(text, "test.js").unwrap().to_string()
}

#[test]
fn without_an_embedder_there_are_none() {
    let mut js = runtime(&Host::default());
    assert_eq!(eval(&mut js, "'serviceWorker' in navigator || 'ServiceWorker' in window"), "false");
}

#[test]
fn a_registration_is_asked_for() {
    let host = Host { offers: true, ..Host::default() };
    let mut js = runtime(&host);
    assert_eq!(eval(&mut js, "navigator.serviceWorker.controller === null"), "true");
    eval(&mut js, "navigator.serviceWorker.register('sw.js').then((r) => { window.r = r }); 0");
    let id = {
        let told = host.told.borrow();
        let note = told.iter().find(|n| n.what == "register").unwrap();
        assert_eq!(note.texts, ["https://example.com/dir/sw.js", "", "classic", "imports"]);
        note.id
    };
    let texts = ["7", "https://example.com/dir/", "imports", "9", "https://example.com/dir/sw.js", "installing", "", "", "", "", "", "", "new"];
    js.service_note(ServiceNote::new("done", id, texts.map(str::to_owned).into()));
    assert_eq!(eval(&mut js, "r.scope + r.installing.state + r.active"), "https://example.com/dir/installingnull");
    // This host accepts ordinary requests but refuses transfers.
    assert_eq!(
        eval(
            &mut js,
            "var buffer = new ArrayBuffer(9), ch = new MessageChannel(), got = '', error = '';
        ch.port1.onmessage = e => got = e.data;
        try { r.installing.postMessage(buffer, [buffer, ch.port2]); } catch(e) { error = e.name }
        ch.port2.postMessage('ok');
        [error,buffer.byteLength].join()"
        ),
        "InvalidStateError,9"
    );
    js.run_until_idle(std::time::Duration::from_secs(1));
    assert_eq!(eval(&mut js, "got"), "ok");
}
