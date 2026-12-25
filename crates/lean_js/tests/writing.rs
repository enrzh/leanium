//! `document.open`, `write` and `close` without a parser of the embedder.

#[macro_use]
mod common;

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use common::{check, run};
use lean_dom::NodeId;
use lean_js::{DomView, FrameId, FrameInit, JsConfig, JsHost, JsRuntime, ResourceKind, Sandbox};

#[derive(Clone, Default)]
struct Host {
    log: Rc<RefCell<Vec<String>>>,
    /// Says that empty frames have loaded at once.
    prompt: bool,
}

impl JsHost for Host {
    no_trusted_types!();
    fn log(&mut self, _: lean_js::LogLevel, message: &str) {
        self.log.borrow_mut().push(message.to_owned());
    }
    fn open_frame(&mut self, _: &DomView, _: NodeId) -> Option<FrameInit> {
        let document = lean_dom::parse_html(b"", None);
        Some(FrameInit::new(Box::new(self.clone()), document, "about:blank"))
    }
    fn document_opened(&mut self) {
        self.log.borrow_mut().push("opened".to_owned());
    }
    fn empty_frame_inserted(&mut self, _: &DomView, _: NodeId) -> bool {
        self.prompt
    }
}

const URL: &str = "https://example.com/a?b#c";
const LONG: Duration = Duration::from_secs(5);

/// A page that has loaded, with an empty frame, whose document is `d`.
fn start(html: &str) -> (JsRuntime, Host) {
    let host = Host { prompt: true, ..Host::default() };
    let document = lean_dom::parse_html(html.as_bytes(), None);
    let mut js = JsRuntime::new(JsConfig::default(), Box::new(host.clone()), document, URL).unwrap();
    js.fire_dom_content_loaded();
    js.fire_load();
    js.eval(
        "log = []; f = document.createElement('iframe'); f.onload = () => log.push('frame');
         document.body.append(f); d = f.contentDocument; w = f.contentWindow;
         html = () => (d.doctype ? '!' : '') + d.documentElement?.outerHTML; 1",
        "start.js",
    )
    .unwrap();
    (js, host)
}

fn took(js: &mut JsRuntime) -> String {
    js.run_until_idle(LONG);
    run(js, "log.splice(0).join()")
}

#[test]
fn written_in_pieces() {
    let (mut js, _) = start("<body>");
    // The empty document has loaded before script goes on.
    assert_eq!(run(&mut js, "log.splice(0).join()"), "frame");
    check(
        &mut js,
        &[
            ("d.open() === d && d.childNodes.length", "0"),
            ("d.readyState + d.URL + d.compatMode", "loadinghttps://example.com/a?bCSS1Compat"),
            ("for (const c of '<!DOCTYPE html><title>t</title><p class=x>a&amp;b<i>c</p>d<!-- e') d.write(c); d.querySelector('.x').textContent", "a&bc"),
            ("d.compatMode + d.readyState", "CSS1Compatloading"),
            ("d.close(); html()", "!<html><head><title>t</title></head><body><p class=\"x\">a&amp;b<i>c</i></p><i>d<!-- e--></i></body></html>"),
            ("d.readyState + d.title + d.querySelectorAll('i').length", "interactivet2"),
        ],
    );
    assert_eq!(took(&mut js), "frame");
    check(
        &mut js,
        &[
            ("d.readyState", "complete"),
            // Once it is loaded, writing opens it anew.
            ("d.write('a&am'); d.write('p;b'); d.body.textContent + d.readyState + d.doctype", "a&bloadingnull"),
            ("d.close(); d.body.innerHTML", "a&amp;b"),
            ("d.open(); d.open(); d.close(); html()", "<html><head></head><body></body></html>"),
            ("d.close(); d.close(); d.body.innerHTML = '<b>'; d.querySelectorAll('b').length", "1"),
        ],
    );
    assert_eq!(took(&mut js), "frame");
}

#[test]
fn listeners_go_and_events_come() {
    let (mut js, host) = start("<body>");
    took(&mut js);
    check(
        &mut js,
        &[
            ("old = d.body; for (const t of [d, w, old]) for (const e of ['x', 'load']) t.addEventListener(e, () => log.push('old')); old.onclick = w.onload = () => log.push('old'); d.open(); 1", "1"),
            ("for (const t of [d, w, old]) t.dispatchEvent(new Event('x', { bubbles: true })); old.click(); [old.onclick, w.onload, old.isConnected, log.length].join()", ",,false,0"),
            ("d.onreadystatechange = () => log.push(d.readyState); d.addEventListener('DOMContentLoaded', () => log.push('content')); w.addEventListener('load', (e) => log.push('load' + e.isTrusted)); 1", "1"),
            ("d.write('<script>parent.log.push(document === parent.d, document.currentScript.nextSibling)</script><p>'); d.close(); log.push('closed'); 1", "1"),
        ],
    );
    assert_eq!(took(&mut js), "true,,interactive,closed,content,complete,loadtrue,frame");
    assert_eq!(host.log.borrow().iter().filter(|l| *l == "opened").count(), 1);
}

/// The attribute of a handler stays, but it is not made again from it.
#[test]
fn handlers_of_the_markup_go() {
    let (mut js, _) = start("<body>");
    took(&mut js);
    check(
        &mut js,
        &[
            ("d.body.innerHTML = '<p onclick=\"parent.log.push(1)\"></p><b onclick=\"parent.log.push(2)\"></b>'; [p, b] = d.body.children; p.click(); d.body.setAttribute('onload', 'parent.log.push(3)'); w.dispatchEvent(new Event('load')); log.splice(0).join()", "1,3"),
            ("d.open(); for (const t of [p, b]) t.click(); w.dispatchEvent(new Event('load')); [p.onclick, b.onclick, w.onload, p.hasAttribute('onclick'), log.length].join()", ",,,true,0"),
            // Another text makes another one.
            ("p.setAttribute('onclick', 'parent.log.push(4)'); p.click(); b.onclick = () => log.push(5); b.click(); log.splice(0).join()", "4,5"),
            ("d.write('<body onload=\"parent.log.push(6)\">'); d.close(); 1", "1"),
        ],
    );
    assert_eq!(took(&mut js), "6,frame");
}

#[test]
fn scripts_that_write() {
    let (mut js, _) = start("<body>");
    took(&mut js);
    check(
        &mut js,
        &[
            // What a script writes comes behind it, before the rest.
            ("d.open(); d.write(`<body>1<script>document.write('<b>2</b><script>document.write(\"3\")</scr' + 'ipt>4'); parent.seen = document.body.textContent.slice(-1)</script>5`); d.close(); [...d.body.childNodes].filter((n) => n.localName !== 'script').map((n) => n.textContent).join('')", "12345"),
            ("seen", "4"),
            // `open` has no effect in there, and `close` waits.
            ("d.open(); d.write(`<p>1<script>document.open(); document.write('2'); document.close(); document.write('3')</script>4`); d.body.innerHTML.replace(/<script.*script>/, '')", "<p>1234</p>"),
            // One that writes itself ends.
            ("n = 0; d.open(); d.write(`<script>parent.n++; document.write(document.currentScript.outerHTML)</script>x`); d.close(); [n < 50, d.body.textContent.endsWith('x')].join()", "true,true"),
            // The parser stands in what script removes.
            ("d.open(); d.write(`<div><b><script>document.body.remove(); document.write('<i>')</script>x`); d.write('<table>y'); d.close(); d.body === null", "true"),
            ("d.open(); d.write(`<b><p><script>const b = document.querySelector('b'), q = document.querySelector('p'); document.body.append(q); q.append(b)</script></b>x`); d.close(); d.body.textContent.endsWith('x')", "true"),
            ("d.open(); d.write('<p>1<script>frameElement.remove()</script>2'); d.write('3'); d.close(); 1", "1"),
        ],
    );
    js.collect_garbage();
    took(&mut js);
}

#[test]
fn scripts_from_outside() {
    let (mut js, _) = start("<body>");
    took(&mut js);
    js.eval(
        "d.open(); w.log = log; d.write('<link rel=stylesheet href=/s.css><script defer src=/last.js></script><p>1<script src=/a.js></script><p id=q>2'); d.write('3');
         d.addEventListener('DOMContentLoaded', () => log.push('content')); d.close(); 1",
        "",
    )
    .unwrap();
    let frame = js.frames_below(lean_js::FrameId::MAIN)[0];
    assert_eq!(run(&mut js, "[d.querySelector('#q'), d.readyState].join()"), ",loading");
    let wanted = js.in_frame(frame, |js| js.take_resource_requests()).unwrap();
    let urls: Vec<_> = wanted.iter().map(|r| (r.kind, r.url.as_str())).collect();
    assert_eq!(urls, [(ResourceKind::Stylesheet, "https://example.com/s.css"), (ResourceKind::Script, "https://example.com/a.js")]);
    let (sheet, script) = (wanted[0].node, wanted[1].node);
    js.in_frame(frame, |js| {
        // It writes, and so does one that it writes.
        js.run_script(script, "log.push(!!document.querySelector('#q')); document.write('<b>x<script src=/b.js></scr' + 'ipt>y')", "a").unwrap();
        js.resource_done(script, true);
    });
    assert_eq!(run(&mut js, "d.querySelector('#q') + d.querySelector('b').textContent"), "nullx");
    let next = js.in_frame(frame, |js| js.take_resource_requests()).unwrap();
    assert_eq!(next.len(), 1);
    // This one is lost.
    js.in_frame(frame, |js| js.resource_done(next[0].node, false));
    assert_eq!(run(&mut js, "d.querySelector('b').textContent + d.querySelector('#q').textContent + d.readyState"), "xy23interactive");
    assert_eq!(took(&mut js), "false");
    let last = js.in_frame(frame, |js| js.take_resource_requests()).unwrap();
    assert_eq!(last[0].url, "https://example.com/last.js");
    js.in_frame(frame, |js| {
        js.run_script(last[0].node, "log.push(document.readyState)", "a").unwrap();
        js.resource_done(last[0].node, true);
    });
    // The style sheet holds up both, as that is simpler than to look closely.
    assert_eq!(took(&mut js), "interactive");
    js.in_frame(frame, |js| js.resource_done(sheet, true));
    assert_eq!(took(&mut js), "content,frame");
}

#[test]
fn the_page_itself() {
    let (mut js, host) = start("<body><p>old");
    took(&mut js);
    check(
        &mut js,
        &[("mark = 1; document.write('<title>new</title><p>'); document.write('text'); document.close(); [document.title, document.body.textContent, document.URL, mark].join()", "new,text,https://example.com/a?b#c,1")],
    );
    js.run_until_idle(LONG);
    assert_eq!(run(&mut js, "document.readyState"), "complete");
    // The embedder may not have noticed.
    js.eval("addEventListener('load', () => log.push('again'))", "").unwrap();
    js.fire_load();
    assert_eq!(took(&mut js), "");
    // A script that comes too late destroys nothing.
    js.eval("s = document.createElement('script'); s.src = '/late.js'; document.body.append(s)", "").unwrap();
    let late = js.take_resource_requests();
    js.run_script(late[0].node, "document.write('gone')", "late.js").unwrap();
    js.resource_done(late[0].node, true);
    assert_eq!(run(&mut js, "document.title"), "new");
    assert!(host.log.borrow().iter().any(|l| l.contains("came after loading")), "{:?}", host.log);
    // Before it has loaded, there is no such danger.
    js.replace_document(lean_dom::parse_html(b"<p>kept", None), URL).unwrap();
    check(&mut js, &[("document.write('<i>'); document.body.innerHTML", "<p>kept</p><i></i>")]);
}

#[test]
fn other_documents() {
    let (mut js, _) = start("<body>");
    check(
        &mut js,
        &[
            ("i = document.implementation.createHTMLDocument('t'); i.open(); i.childNodes.length", "0"),
            ("i.write('<!DOCTYPE html><p>a&am'); i.write('p;b'); i.writeln('c'); i.close(); i.body.innerHTML", "<p>a&amp;bc\n</p>"),
            ("x = document.implementation.createDocument(null, 'x'); ['open', 'write', 'close'].map((m) => { try { x[m]('') } catch (e) { return e.name } }).join()", "InvalidStateError,InvalidStateError,InvalidStateError"),
        ],
    );
}

/// An empty frame hears `load` inside the call that inserts it; one that is
/// loaded from somewhere is up to the host.
#[test]
fn empty_frames_load_at_once() {
    let (mut js, _) = start("<body>");
    took(&mut js);
    check(
        &mut js,
        &[
            ("add = (set) => { const e = document.createElement('iframe'); set(e); e.onload = () => log.push('load'); document.body.append(e); log.push('next'); return log.splice(0).join() }; add(() => {})", "load,next"),
            ("add((e) => e.src = 'about:blank#x')", "load,next"),
            ("add((e) => e.src = '/x') + add((e) => e.srcdoc = 'x')", "nextnext"),
            // It may go away in its own event.
            ("add((e) => e.addEventListener('load', () => e.remove()))", "load,next"),
            ("document.body.innerHTML = '<iframe onload=\"log.push(1)\"></iframe>'; log.splice(0).join()", "1"),
        ],
    );
}

/// Writing one character at a time costs the same for each.
#[test]
fn many_small_pieces() {
    let (mut js, _) = start("<body>");
    let time = |js: &mut JsRuntime, n: u32| {
        let from = std::time::Instant::now();
        let source = format!("d.open(); for (let i = 0; i < {n}; i++) d.write(i % 40 ? 'a' : '<p>'); d.close(); d.body.children.length");
        assert_eq!(run(js, &source), (n / 40).to_string());
        from.elapsed()
    };
    time(&mut js, 1000);
    let (few, many) = (time(&mut js, 5000), time(&mut js, 40_000));
    println!("5000 pieces {few:?}, 40000 {many:?}");
    assert!(many < few * 40, "{few:?} {many:?}");
}

/// Scripts that move, remove and write at random, in pieces of any size.
#[test]
fn hostile() {
    let (mut js, _) = start("<body>");
    js.eval(
        r#"
        let seed = 7; r = (n) => (seed = (seed * 1103515245 + 12345) & 0x7fffffff) % n;
        any = (doc) => { const all = [...doc.querySelectorAll('*')]; return all[r(all.length)] ?? doc.body };
        acts = [
          (doc) => any(doc)?.remove(), (doc) => { try { any(doc)?.append(any(doc)) } catch {} },
          (doc) => doc.write(bits[r(bits.length)]), (doc) => doc.open(), (doc) => doc.close(),
          (doc) => { const e = any(doc); if (e && r(3) === 0) e.innerHTML = '<table><b>' }, (doc) => doc.body?.replaceWith(doc.createElement('frameset')),
          (doc) => doc.documentElement?.remove(), (doc) => { try { doc.append(any(doc)) } catch {} },
        ];
        act = (doc) => { if (r(4)) acts[r(acts.length)](doc) };
        bits = ['<p>', '</p>', '<b>', '</b>', '<table>', '<tr><td>', '</table>', 'text', '<a><div>', '</a>', '<svg><title>', '</svg>', '<template>', '</template>',
          '<script>parent.act(document)</' + 'script>', '<script>parent.act(document); parent.act(document)</' + 'script>', '<!--', '-->', '&am', 'p;', '<select><option>', '<body x>', '<frameset>', '<iframe></iframe>', '<html y>'];
        1"#,
        "",
    )
    .unwrap();
    for round in 0..150 {
        let source = "seed += 13; if (r(3)) d.open(); for (let i = 0; i < 30; i++) { const t = bits[r(bits.length)]; const at = r(t.length); d.write(t.slice(0, at)); d.write(t.slice(at)); if (r(20) === 0) act(d) } if (r(3)) d.close(); d.querySelectorAll('*').length >= 0";
        assert_eq!(run(&mut js, source), "true", "round {round}");
        if round % 10 == 0 {
            js.collect_garbage();
            js.run_until_idle(LONG);
        }
    }
}

/// Script may write into a document of its origin whose own script may not run,
/// and nothing of what it writes there runs.
#[test]
fn a_sandbox_without_scripts() {
    let host = Host::default();
    let document = lean_dom::parse_html(b"<iframe id=f></iframe>", None);
    let mut js = JsRuntime::new(JsConfig::default(), Box::new(host.clone()), document, URL).unwrap();
    let element = js.with_document(|d| d.descendants(d.root()).find(|&n| d.tag_name(n) == Some("iframe")).unwrap());
    let mut init = FrameInit::new(Box::new(host), lean_dom::parse_html(b"", None), "about:blank");
    init.sandbox = Some(Sandbox::parse("allow-same-origin"));
    let id = js.create_frame(FrameId::MAIN, element, init).unwrap();
    check(
        &mut js,
        &[(
            "ran = []; d = f.contentDocument; d.open(); d.write('<script>parent.ran.push(1)</script><script src=/a.js></script><script defer src=/b.js></script>');
             d.write('<script type=module>parent.ran.push(2)</script><p id=p onclick=\"parent.ran.push(3)\"><img src=x onerror=\"parent.ran.push(4)\">'); d.close();
             s = d.createElement('script'); s.textContent = 'parent.ran.push(5)'; d.body.append(s); d.getElementById('p').click(); ran.length",
            "0",
        )],
    );
    js.in_frame(id, |js| assert!(js.take_resource_requests().iter().all(|r| r.kind != ResourceKind::Script)));
    js.run_until_idle(LONG);
    check(&mut js, &[("ran.join()", "")]);
}
