//! `FontFace` and `document.fonts`, with a host that has no fonts but says so.

#[macro_use]
mod common;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use common::check;
use lean_js::{CanvasFont, DomView, FontOrder, FoundFont, JsConfig, JsHost, JsRuntime, LogLevel};

/// What was asked, in short, and whether the next font to be shown was given away.
#[derive(Clone, Default)]
struct Host(Rc<RefCell<Vec<String>>>, Rc<Cell<bool>>);

impl JsHost for Host {
    no_trusted_types!();
    fn log(&mut self, _: LogLevel, _: &str) {}
    fn script_font(&mut self, _: &DomView, number: u32, order: FontOrder) -> Option<bool> {
        let (said, answer) = match order {
            FontOrder::Load { text, data: Some(data) } => (format!("bytes {number} {} {}", text.family, data.len()), Some(data.first() == Some(&1))),
            FontOrder::Load { text, data: None } => (format!("load {number} {} {} {} {}", text.family, text.source, text.weight, text.unicode_range), None),
            FontOrder::Show => (format!("show {number}"), Some(!self.1.replace(false))),
            FontOrder::Hide => (format!("hide {number}"), Some(true)),
        };
        self.0.borrow_mut().push(said);
        answer
    }
    fn fonts_for(&mut self, _: &DomView, font: &CanvasFont, text: &str, load: Option<u32>) -> Option<Vec<FoundFont>> {
        if let Some(number) = load {
            self.0.borrow_mut().push(format!("wait {number} {} {} {text}", font.weight, font.families));
            return None;
        }
        let here = &*font.families == "Sheet";
        Some(vec![FoundFont { rule: 0, number: 0, here, family: font.families.to_string(), style: "italic", weight: (400, 700) }])
    }
}

fn page() -> (JsRuntime, Host) {
    let host = Host::default();
    let js = JsRuntime::new(JsConfig::default(), Box::new(host.clone()), lean_dom::parse_html(b"<p>x", None), "https://example.com/").unwrap();
    (js, host)
}

fn eval(js: &mut JsRuntime, source: &str) {
    js.eval(source, "t.js").unwrap();
    js.run_until_idle(Duration::from_millis(50));
}

fn asked(host: &Host) -> String {
    host.0.borrow_mut().drain(..).collect::<Vec<_>>().join("; ")
}

#[test]
fn a_face_from_a_url_loads_when_it_is_asked_for() {
    let (mut js, host) = page();
    js.fire_load();
    eval(
        &mut js,
        "out = []; for (const t of ['loading', 'loadingdone', 'loadingerror']) document.fonts.addEventListener(t, (e) => out.push(t + e.fontfaces.length));
         f = new FontFace('A', 'url(a.woff2)', { weight: '700', unicodeRange: 'U+41-5a' })",
    );
    check(&mut js, &[("[f.status, f.family, f.weight, f.style, f.unicodeRange, f.stretch].join()", "unloaded,A,700,normal,U+41-5a,normal")]);
    assert_eq!(asked(&host), "");
    eval(&mut js, "p = f.load(); p.then((x) => out.push(x === f)); f.load()");
    assert_eq!(asked(&host), "load 1 A url(a.woff2) 700 U+41-5a");
    check(&mut js, &[("[f.status, p === f.loaded, document.fonts.status].join()", "loading,true,loaded")]);
    eval(&mut js, "document.fonts.add(f).add(f); document.fonts.ready.then((s) => out.push('ready' + s.size))");
    check(&mut js, &[("[document.fonts.status, document.fonts.size, document.fonts.has(f), [...document.fonts][0] === f].join()", "loading,1,true,true")]);
    js.font_answered(1, true);
    js.run_until_idle(Duration::from_millis(50));
    assert_eq!(asked(&host), "show 1");
    check(&mut js, &[("[f.status, document.fonts.status].join()", "loaded,loaded"), ("out.sort().join()", "loading0,loadingdone1,ready1,true")]);
    eval(&mut js, "out = [document.fonts.delete(f), document.fonts.delete(f), document.fonts.size]; document.fonts.add(f); document.fonts.clear()");
    assert_eq!(asked(&host), "hide 1; show 1; hide 1");
    check(&mut js, &[("out.join()", "true,false,0")]);
}

#[test]
fn bytes_are_there_at_once() {
    let (mut js, host) = page();
    eval(
        &mut js,
        "out = []; a = new FontFace('A', new Uint8Array([1, 2, 3]).buffer); b = new FontFace('B', new DataView(new ArrayBuffer(9), 1, 2)); c = new FontFace('C', 'nothing');
         first = [a, b, c].map((f) => f.status).join(); for (const f of [a, b, c]) f.loaded.catch((e) => out.push(e.name)); document.fonts.add(a)",
    );
    check(&mut js, &[("first", "loaded,error,error"), ("out.join()", "SyntaxError,SyntaxError")]);
    assert_eq!(asked(&host), "bytes 1 A 3; bytes 2 B 2; show 1");
    // One that cannot be loaded is told so.
    eval(&mut js, "out = []; d = new FontFace('D', 'url(d)'); d.load().catch((e) => out.push(e.name, d.status))");
    js.font_answered(4, false);
    js.run_until_idle(Duration::from_millis(50));
    check(&mut js, &[("out.join()", "NetworkError,error")]);
    check(&mut js, &[("try { new FontFace('x') } catch (e) { e.name }", "TypeError"), ("try { document.fonts.add({}) } catch (e) { e.name }", "TypeError")]);
}

#[test]
fn load_waits_for_the_host_and_lists_the_faces() {
    let (mut js, host) = page();
    eval(
        &mut js,
        "out = []; document.fonts.load('italic bold 20px Sheet').then((l) => out.push(l.length, l[0].family, l[0].weight, l[0].status, l[0] instanceof FontFace));
         document.fonts.load('20px Gone', 'q').catch((e) => out.push(e.name)); document.fonts.load('nonsense').catch((e) => out.push(e.name))",
    );
    assert_eq!(asked(&host), "wait 1 700 Sheet  ; wait 2 400 Gone q");
    check(&mut js, &[("out.join()", "SyntaxError")]);
    js.font_answered(1, true);
    js.font_answered(2, true);
    js.run_until_idle(Duration::from_millis(50));
    check(&mut js, &[("out.join()", "SyntaxError,1,Sheet,400 700,loaded,true,NetworkError")]);
    check(&mut js, &[("[document.fonts.check('1em Sheet'), document.fonts.check('1em Gone')].join()", "true,false")]);
}

#[test]
fn a_font_that_the_host_has_given_away_is_loaded_again() {
    let (mut js, host) = page();
    eval(&mut js, "a = new FontFace('A', new Uint8Array([1, 2, 3])); document.fonts.add(a); document.fonts.delete(a)");
    assert_eq!(asked(&host), "bytes 1 A 3; show 1; hide 1");
    host.1.set(true);
    eval(&mut js, "document.fonts.add(a); document.fonts.delete(a)");
    assert_eq!(asked(&host), "show 1; bytes 1 A 3; show 1; hide 1");
    // One with a URL takes a while.
    eval(&mut js, "b = new FontFace('B', 'url(b)'); document.fonts.add(b)");
    js.font_answered(2, true);
    eval(&mut js, "document.fonts.delete(b)");
    asked(&host);
    host.1.set(true);
    eval(&mut js, "document.fonts.add(b)");
    assert_eq!(asked(&host), "show 2; load 2 B url(b) normal U+0-10FFFF");
    js.font_answered(2, true);
    js.run_until_idle(Duration::from_millis(50));
    assert_eq!(asked(&host), "show 2");
    check(&mut js, &[("[a.status, b.status].join()", "loaded,loaded")]);
}

/// A page cannot see who waits, so the memory has to tell.
#[test]
fn nobody_waits_for_a_font_that_is_none() {
    const COUNT: usize = 20_000;
    let (mut js, host) = page();
    let round = format!("for (let i = 0; i < {COUNT}; i++) document.fonts.load('nonsense').catch(() => {{}})");
    let mut used = || {
        eval(&mut js, &round);
        js.collect_garbage();
        js.memory_usage().heap_used
    };
    // What the first one leaves behind is there once.
    let (_, before, after) = (used(), used(), used());
    // Each would be a promise, its function and an entry of a map, more than 100 bytes.
    assert!(after.saturating_sub(before) < COUNT * 40, "{before} {after}");
    assert_eq!(asked(&host), "");
}

#[test]
fn removing_a_loading_rule_rejects_both_promises() {
    struct Sheet(Rc<Cell<bool>>);
    impl JsHost for Sheet {
        no_trusted_types!();
        fn log(&mut self, _: LogLevel, _: &str) {}
        fn sheet_fonts(&mut self, _: &DomView, _: Option<usize>) -> Vec<lean_js::SheetFont> {
            if !self.0.get() { return Vec::new(); }
            vec![lean_js::SheetFont {
                rule: 0, key: "a".into(), family: "Icons".into(), style: "normal",
                weight: "400".into(), range: "U+41".into(), status: "loading",
            }]
        }
        fn fonts_for(&mut self, _: &DomView, _: &CanvasFont, _: &str, load: Option<u32>) -> Option<Vec<FoundFont>> {
            load.is_none().then(|| vec![FoundFont {
                rule: 0, number: 0, here: false, family: "Icons".into(), style: "normal", weight: (400, 400),
            }])
        }
    }
    let present = Rc::new(Cell::new(true));
    let mut js = JsRuntime::new(JsConfig::default(), Box::new(Sheet(present.clone())),
        lean_dom::parse_html(b"<p>", None), "https://example.test/").unwrap();
    js.fire_load();
    eval(&mut js, "var out = [], [face] = document.fonts;
        face.loaded.catch(e => out.push(e.name));
        document.fonts.load('16px Icons', 'A').catch(e => out.push(e.name));
        document.fonts.ready.then(() => out.push('ready'))");
    present.set(false);
    js.update_fonts(false, true);
    js.run_until_idle(Duration::from_millis(50));
    check(&mut js, &[("[face.status, out.sort()].join()", "error,NetworkError,NetworkError,ready")]);
}

#[test]
fn css_loads_have_individual_promises_and_one_ready_cycle() {
    struct Sheets(Rc<Cell<[&'static str; 2]>>);
    impl JsHost for Sheets {
        no_trusted_types!();
        fn log(&mut self, _: LogLevel, _: &str) {}
        fn sheet_fonts(&mut self, _: &DomView, load: Option<usize>) -> Vec<lean_js::SheetFont> {
            let mut states = self.0.get();
            if let Some(s) = load.and_then(|i| states.get_mut(i)) {
                *s = "loading";
                self.0.set(states);
            }
            states.into_iter().enumerate().map(|(rule, status)| lean_js::SheetFont {
                rule,
                key: "shared".into(),
                family: "Icons".into(),
                style: "normal",
                weight: "400".into(),
                range: format!("U+4{rule}"),
                status,
            }).collect()
        }
    }

    let states = Rc::new(Cell::new(["unloaded"; 2]));
    let mut js = JsRuntime::new(
        JsConfig::default(), Box::new(Sheets(states.clone())),
        lean_dom::parse_html(b"<p>", None), "https://example.test/",
    ).unwrap();
    js.fire_load();
    eval(&mut js, "var out = [], f = document.fonts, [a,b] = f, old = f.ready;
        for (const t of ['loading','loadingdone','loadingerror']) f.addEventListener(t, e =>
          out.push(t + e.fontfaces.map(x => x.unicodeRange).join()));
        a.load().then(x => out.push(x === a)); b.load().catch(e => out.push(e.name));
        f.ready.then(() => out.push('ready'))");
    check(&mut js, &[("[a.status,b.status,f.status,old === f.ready,out].join()", "loading,loading,loading,false,loading")]);
    states.set(["loaded", "loading"]);
    js.update_fonts(true, true);
    js.run_until_idle(Duration::from_millis(50));
    check(&mut js, &[("[a.status,b.status,out].join()", "loaded,loading,loading,true")]);
    states.set(["loaded", "error"]);
    js.update_fonts(false, true);
    js.run_until_idle(Duration::from_millis(50));
    check(&mut js, &[("out.join()", "loading,true,NetworkError,ready,loadingdoneU+40,loadingerrorU+41")]);
}
