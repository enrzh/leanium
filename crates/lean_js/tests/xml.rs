//! Documents without a window: `DOMParser`, `XMLSerializer`, XML markup.

mod common;
use common::*;

fn page_run(source: &str) -> String {
    let (mut js, _) = page("<!DOCTYPE html><body></body>");
    run(&mut js, source)
}

#[test]
fn documents_of_all_types() {
    let (mut js, _) = page("<!DOCTYPE html><body></body>");
    check(
        &mut js,
        &[
            ("const parse = (text, type) => new DOMParser().parseFromString(text, type); const x = parse('<!DOCTYPE r [<!ENTITY e \"big\">]><r xmlns:p=\"urn:p\"><p:Item/><![CDATA[x<y]]><?pi data?>&e;</r>', 'text/xml'); \
              [x.nodeType, x.contentType, x.documentElement.tagName, x.querySelector('Item').prefix, x.documentElement.childNodes[1].nodeType, x instanceof XMLDocument, x.doctype.name].join()", "9,text/xml,r,p,4,true,r"),
            ("[x.documentElement.ownerDocument === x, x.ownerDocument, x.documentElement.isConnected, x.defaultView].join()", "true,,false,"),
            ("['application/xml', 'application/xhtml+xml', 'image/svg+xml'].map((t) => parse('<a/>', t).contentType).join()", "application/xml,application/xhtml+xml,image/svg+xml"),
            ("['', 'text/plain', 'TEXT/XML', 'text/xml;charset=utf-8'].map((t) => { try { parse('<a/>', t); return 'fine'; } catch (e) { return e.name; } }).join()", "TypeError,TypeError,TypeError,TypeError"),
            ("const h = parse('<!DOCTYPE html><title> a  b </title><body class=q><p>x', 'text/html'); [h.title, h.body.className, h.doctype.name, h.compatMode, h.head.tagName, h instanceof HTMLDocument].join()", "a b,q,html,CSS1Compat,HEAD,true"),
            ("parse('<p>', 'text/html').compatMode", "BackCompat"),
            ("parse('<a><b></a>', 'text/xml').querySelector('parsererror') !== null", "true"),
            // Names keep their case, and markup is XML.
            ("x.createElement('Foo').tagName + h.createElement('Foo').tagName + x.createElement('Foo').namespaceURI", "FooFOOnull"),
            ("x.documentElement.innerHTML = '<B/>&amp;<c></c>'; x.documentElement.outerHTML", "<r xmlns:p=\"urn:p\"><B/>&amp;<c/></r>"),
            ("x.documentElement.firstChild.outerHTML = '<p:n/>'; x.documentElement.firstChild.namespaceURI", "urn:p"),
            ("x.documentElement.insertAdjacentHTML('beforeend', '<d>')", "!Uncaught SyntaxError: error on line 1 at column 4: the element `d` has no end tag"),
            ("x.documentElement.childNodes.length", "3"),
            ("x.createCDATASection('a]b').nodeType + x.createProcessingInstruction('t', 'd').target", "4t"),
            ("x.documentElement.append(x.createComment('a--b')); x.documentElement.innerHTML", "!Uncaught InvalidStateError: the node cannot be written as well-formed XML"),
        ],
    );
}

#[test]
fn writing_xml() {
    let (mut js, _) = page("<!DOCTYPE html><body><br><p title='a&quot;<'>x &amp; y</p></body>");
    check(
        &mut js,
        &[
            ("const write = (n) => new XMLSerializer().serializeToString(n); write(document.body)", "<body xmlns=\"http://www.w3.org/1999/xhtml\"><br /><p title=\"a&quot;&lt;\">x &amp; y</p></body>"),
            ("write(document).startsWith('<!DOCTYPE html><html xmlns=')", "true"),
            ("const i = document.implementation; write(i.createDocument('urn:x', 'a:b', i.createDocumentType('b', 'P', 'S')))", "<!DOCTYPE b PUBLIC \"P\" \"S\"><a:b xmlns:a=\"urn:x\"/>"),
            ("i.createDocument(null, '').documentElement", "null"),
            ("[i.createHTMLDocument('a<b').title, i.createHTMLDocument().doctype.name].join()", "a<b,html"),
            ("i.createDocumentType('a b', '', '')", "!Uncaught InvalidCharacterError: the name is not one for a doctype"),
            ("write({})", "!Uncaught TypeError: the parameter is not a node"),
        ],
    );
}

/// Scripts of such documents never run, also not after they moved.
#[test]
fn scripts_of_parsed_documents_stay_dead() {
    assert_eq!(
        page_run("let hit = 0; for (const [m, t] of [['<script>hit++</script>', 'text/html'], ['<script xmlns=\"http://www.w3.org/1999/xhtml\">hit++</script>', 'text/xml']]) \
             document.body.append(document.adoptNode(new DOMParser().parseFromString(m, t).querySelector('script'))); hit + ',' + document.body.childNodes.length"),
        "0,2"
    );
}

/// Neither entities nor many documents get past the limits.
#[test]
fn hostile_documents() {
    let laughs = "const e = ['<!ENTITY a0 \"<b/><b/><b/><b/><b/><b/><b/><b/><b/><b/>\">']; for (let i = 1; i < 12; i++) e.push(`<!ENTITY a${i} \"${`&a${i - 1};`.repeat(10)}\">`); \
         const d = new DOMParser().parseFromString(`<!DOCTYPE r [${e.join('')}]><r>&a11;</r>`, 'text/xml'); d.querySelector('parsererror') !== null || d.querySelectorAll('*').length < 5e6";
    assert_eq!(page_run(laughs), "true");
    assert_eq!(
        page_run("const deep = '<a>'.repeat(50000) + '</a>'.repeat(50000); const d = new DOMParser().parseFromString(deep, 'text/xml'); new XMLSerializer().serializeToString(d).length > 0 && d.cloneNode !== undefined"),
        "true"
    );
    // A document stays one as long as script has a node of it.
    let (mut js, _) = page("<!DOCTYPE html><body></body>");
    run(&mut js, "globalThis.kept = new DOMParser().parseFromString('<a><b/></a>', 'text/xml').querySelector('b'); 0");
    js.collect_garbage();
    run(&mut js, "for (let i = 0; i < 2000; i++) new DOMParser().parseFromString('<a><b/></a>', 'text/xml'); 0");
    js.collect_garbage();
    assert_eq!(run(&mut js, "[kept.ownerDocument.nodeType, kept.getRootNode() === kept.ownerDocument, kept.outerHTML].join()"), "9,true,<b/>");
    assert!(js.with_document(|d| d.node_count()) < 100);
}

#[test]
fn events_made_the_old_way() {
    let (mut js, _) = page("<!DOCTYPE html><body></body>");
    check(
        &mut js,
        &[
            ("const e = document.createEvent('CustomEvent'); e.initCustomEvent('a', true, false, 3); [e instanceof CustomEvent, e.type, e.bubbles, e.detail].join()", "true,a,true,3"),
            ("const m = document.createEvent('MouseEvents'); m.initMouseEvent('click', true, true, window, 1, 0, 0, 5, 6); [m.clientX, m.clientY, m.view === window].join()", "5,6,true"),
            ("['Event', 'HTMLEvents', 'KeyboardEvent', 'UIEvents', 'MessageEvent', 'StorageEvent', 'DragEvent'].map((k) => document.createEvent(k).constructor.name).join()", "Event,Event,KeyboardEvent,UIEvent,MessageEvent,StorageEvent,DragEvent"),
            ("['toString', '__proto__', 'PopStateEvent', 'TouchEvent', ''].map((k) => { try { return document.createEvent(k); } catch (e) { return e.name; } }).join()", "NotSupportedError,NotSupportedError,NotSupportedError,NotSupportedError,NotSupportedError"),
        ],
    );
}

#[test]
fn response_xml() {
    let (mut js, host) = page("<!DOCTYPE html><body></body>");
    host.0.borrow_mut().online = true;
    run(&mut js, "globalThis.out = []; const get = (url, type, mime) => { const x = new XMLHttpRequest(); x.open('GET', url); if (type) x.responseType = type; if (mime) x.overrideMimeType(mime); \
         x.onload = () => out.push(`${type}:${(type === 'document' ? x.response : x.responseXML)?.documentElement.tagName}`); x.send(); }; \
         get('data:text/xml,<a/>', ''); get('data:text/html,<a>', ''); get('data:text/html,<a>', 'document'); get('data:text/xml,<a', ''); get('data:text/plain,<q/>', 'document', 'image/svg+xml'); 0");
    let fetches = std::mem::take(&mut host.0.borrow_mut().fetches);
    for f in fetches {
        let (kind, body) = f.url[5..].split_once(',').expect("a data URL");
        let response = lean_js::FetchResponse {
            status: 200,
            headers: vec![("content-type".into(), kind.into())],
            body: body.replace("%3C", "<").replace("%3E", ">").into(),
            url: f.url.clone(),
        };
        js.complete_fetch(f.id, Ok(response));
    }
    js.run_until_idle(std::time::Duration::from_secs(2));
    assert_eq!(run(&mut js, "out.sort().join()"), ":a,:undefined,:undefined,document:HTML,document:q");
}

#[test]
fn copies_of_documents() {
    let (mut js, _) = page("<!DOCTYPE html><body><p id=p>x</p>");
    check(&mut js, &[
        ("c = document.cloneNode(true); [c !== document, c instanceof Document, c.getElementById('p').textContent, c.getElementById('p').ownerDocument === c, c.defaultView].join()", "true,true,x,true,"),
        ("document.cloneNode().childNodes.length", "0"),
        ("d = new DOMParser().parseFromString('<a b=\"c\"><d/></a>', 'text/xml'); c = d.cloneNode(true); c.contentType + new XMLSerializer().serializeToString(c)", "text/xml<a b=\"c\"><d/></a>"),
        ("e = document.createElement('i'); e.setAttributeNS('http://www.w3.org/2000/svg', 'title', 'y'); e.getAttribute('title') + e.title", "y"),
    ]);
}
