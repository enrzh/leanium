//! HTMLAllCollection and legacy features probed by libraries.
mod common;
use common::{check, page, page_with};

#[test]
fn undetectable_but_distinct_and_callable() {
    let (mut js, _) = page("<!doctype html><p id=result>shown</p>");
    check(&mut js, &[
        ("const a = document.all; [typeof a, !!a, a == null, a == undefined, a === undefined, a === null].join()", "undefined,false,true,true,false,false"),
        ("const binding = value => value === document.all ? 'zClosurez' : value ?? ''; binding(undefined)", ""),
        ("a instanceof window.HTMLAllCollection && !(a instanceof HTMLCollection) && a.constructor === HTMLAllCollection", "true"),
        ("Object.prototype.toString.call(a)", "[object HTMLAllCollection]"),
        ("const throws = f => { try { f(); return false } catch(e) { return e instanceof TypeError } }; throws(() => new HTMLAllCollection()) && throws(() => new a())", "true"),
        ("a() === null && a.item() === null && a.item.length === 0 && throws(() => a.namedItem())", "true"),
        ("a(0) === document.documentElement && a('0') === a[0] && a.item(0) === a[0]", "true"),
        ("a('result') === a.result && a.item('result') === document.getElementById('result') && a.namedItem('result') === a.result", "true"),
        ("a[99] === undefined && a(99) === null && a.missing === undefined && a('missing') === null && a.namedItem('') === null", "true"),
        ("for (let i=0; i<80; i++) document.getElementsByTagName('x'+i); document.all === a", "true"),
        ("[...a].map(el => el.localName).join()", "html,head,body,p"),
    ]);
}

#[test]
fn names_keys_and_live_subcollections() {
    let (mut js, _) = page(
        "<div id=g name=no></div><input name=g><svg id=v name=skip></svg><p id=0></p><b id=01></b>",
    );
    check(&mut js, &[
        ("const a = document.all, group = a.g; group instanceof HTMLCollection && group.length === 2 && a('g')[1] === group[1] && a.namedItem('g')[0] === group[0]", "true"),
        ("a.v === document.querySelector('svg') && !('skip' in a) && a.namedItem('no') === null", "true"),
        ("a.namedItem('0').localName === 'p' && a.item('01') === a['01'] && a('01').localName === 'b'", "true"),
        ("Object.keys(a).join()", "0,1,2,3,4,5,6,7"),
        ("Object.getOwnPropertyNames(a).join()", "0,1,2,3,4,5,6,7,g,v,01"),
        ("const desc = Object.getOwnPropertyDescriptor(a,'g'); !desc.enumerable && !desc.writable && desc.value[0] === group[0]", "true"),
        ("const [div,input] = group; input.name = 'other'; group.length === 1 && a.g === div", "true"),
        ("div.id = 'item'; group.length === 0 && a.g === undefined && typeof a.item === 'function' && a('item') === div", "true"),
        ("input.name = div.id = 'g'; document.body.prepend(input); group[0] === input && group[1] === div && a[3] === input", "true"),
        ("input.remove(); a.length === 7 && group.length === 1 && a.g === div", "true"),
        ("div.attachShadow({mode:'open'}).innerHTML = '<i id=inside></i>'; a.inside === undefined && a.length === 7", "true"),
    ]);
}

#[test]
fn names_are_limited_to_all_named_html_elements() {
    let (mut js, _) = page("<body>");
    check(&mut js, &[
        ("const a = document.all; const named = tag => { const el = document.createElement(tag); el.setAttribute('name', 'n'+tag); document.body.append(el); return a['n'+tag] === el }; 'a button embed form frame frameset iframe img input map meta object select textarea'.split(' ').every(named)", "true"),
        ("['area','div','span','p','label','option','output','video'].some(named)", "false"),
    ]);
}

#[test]
fn parsed_documents_have_separate_live_collections() {
    let (mut js, _) = page("<div id=outer></div>");
    check(&mut js, &[
        ("const parser = new DOMParser(), d = parser.parseFromString('<p id=inner>', 'text/html'), a = d.all; a !== document.all && d.all === a && a.outer === undefined && a('inner') === d.body.firstChild", "true"),
        ("d.body.innerHTML = '<img name=image><br>'; a.length === 5 && a.image === d.images[0] && a.inner === undefined", "true"),
        ("const xml = parser.parseFromString('<root><x id=\"q\"/></root>', 'application/xml'); xml.all.length === 2 && xml.all.q === xml.documentElement.firstChild", "true"),
        ("d.scrollingElement === d.body && xml.scrollingElement === xml.documentElement", "true"),
    ]);
}

#[test]
fn legacy_browser_probes() {
    let (mut js, _) = page("<!doctype html><embed name=movie>");
    check(&mut js, &[
        ("document.scrollingElement === document.documentElement && document.embeds === document.plugins && document.embeds.movie === document.all.movie", "true"),
        ("const {plugins:p, mimeTypes:m} = navigator; p === navigator.plugins && m === navigator.mimeTypes && p instanceof PluginArray && m instanceof MimeTypeArray", "true"),
        ("p.refresh() === undefined && [p,m].every(l => !Array.isArray(l) && !l.length && ![...l].length && l.item(0) === null && l.namedItem('application/pdf') === null)", "true"),
        ("const ev = new Event('probe',{cancelable:true}); let seen; window.addEventListener('probe', e => { seen = window.event === e; e.returnValue = false; }); !window.dispatchEvent(ev) && seen && ev.defaultPrevented && !ev.returnValue && window.event === undefined", "true"),
        ("'chrome' in window", "false"),
    ]);
}

/// Without a viewer both lists are empty, see `legacy_browser_probes`. With one they have what the
/// HTML standard writes down for all browsers.
#[test]
fn a_viewer_of_pdf_files_is_in_the_lists() {
    let (mut js, _) = page("");
    check(&mut js, &[("[navigator.pdfViewerEnabled, typeof Plugin, typeof MimeType].join()", "false,function,function")]);
    let config = lean_js::JsConfig { pdf_viewer: true, ..lean_js::JsConfig::default() };
    let (mut js, _) = page_with(config, "");
    check(&mut js, &[
        ("var { plugins: p, mimeTypes: m } = navigator; [navigator.pdfViewerEnabled, p.length, m.length, p === navigator.plugins, m === navigator.mimeTypes].join()", "true,5,2,true,true"),
        ("[...p].map((x) => x.name).join()", "PDF Viewer,Chrome PDF Viewer,Chromium PDF Viewer,Microsoft Edge PDF Viewer,WebKit built-in PDF"),
        ("[...p].every((x) => x instanceof Plugin && x.filename === 'internal-pdf-viewer' && x.description === 'Portable Document Format' && x.length === 2 && x[0] === m[0] && x.item(1) === m[1] && x['text/pdf'] === m[1])", "true"),
        ("[...m].map((x) => [x.type, x.suffixes, x.description, x instanceof MimeType, x.enabledPlugin === p[0]].join()).join(';')", "application/pdf,pdf,Portable Document Format,true,true;text/pdf,pdf,Portable Document Format,true,true"),
        ("p.namedItem('PDF Viewer') === p[0] && p['PDF Viewer'] === p[0] && m.namedItem('text/pdf') === m[1] && m['application/pdf'] === m[0] && p[0].namedItem('text/pdf') === m[1]", "true"),
        ("[p.item(4294967296) === p[0], p.item(5), p[5], p.namedItem('Flash'), m.namedItem('length'), p.refresh()].join()", "true,,,,,"),
        ("[Object.keys(p).join(), Object.keys(m).join(), Object.keys(p[0]).join()].join(';')", "0,1,2,3,4;0,1;0,1"),
        ("'use strict'; (() => { try { p[0] = 1 } catch {} return p[0] instanceof Plugin })()", "true"),
        ("[String(p), String(m), String(p[0]), String(m[0])].join()", "[object PluginArray],[object MimeTypeArray],[object Plugin],[object MimeType]"),
        ("[() => new Plugin(), () => new MimeType(), () => Plugin.prototype.name, () => MimeType.prototype.type].every((f) => { try { f() } catch (e) { return e instanceof TypeError } })", "true"),
    ]);
}
