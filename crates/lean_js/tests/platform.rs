//! Interface objects and features that libraries test for before they run.
mod common;
use common::*;

#[test]
fn interfaces_are_what_their_objects_are_instances_of() {
    let (mut js, _) = page(
        "<style>a{color:red} @media print{b{color:blue}}</style><form id=f><input name=q type=file><select id=s><option>1</select></form>
         <svg id=v viewBox='0 0 10 20'><g><path d='M0 0'/><circle id=c r=4 cx=1.5 transform='translate(3, 4) scale(2)'/><a href=x><text>t</text></a>
         <foo/><linearGradient/></g></svg><math id=m><mi>x</mi></math><video id=vid><track label=L srclang=en></video>",
    );
    check(
        &mut js,
        &[
            ("[document instanceof HTMLDocument, document instanceof Document, String(document), document.constructor.name].join()",
             "true,true,[object HTMLDocument],HTMLDocument"),
            ("Object.getPrototypeOf(HTMLDocument.prototype) === Document.prototype && Object.getPrototypeOf(HTMLDocument) === Document", "true"),
            ("[v, v.querySelector('path'), c, v.querySelector('a'), v.querySelector('text'), v.querySelector('foo'), m, m.firstChild].map(e => e.constructor.name).join()",
             "SVGSVGElement,SVGPathElement,SVGCircleElement,SVGAElement,SVGTextElement,SVGElement,MathMLElement,MathMLElement"),
            ("String(c) + Object.prototype.toString.call(v.querySelector('linearGradient'))", "[object SVGCircleElement][object SVGLinearGradientElement]"),
            ("[c instanceof SVGGeometryElement, c instanceof SVGGraphicsElement, c instanceof SVGElement, c instanceof Element, c instanceof HTMLElement, v instanceof SVGGeometryElement].join()",
             "true,true,true,true,false,false"),
            ("const tr = v.createSVGTransform(), pt = v.createSVGPoint(); tr.setRotate(90, 2, 3); pt.x=4; pt.y=3; const tp=pt.matrixTransform(tr.matrix); [tr.type,Math.round(tp.x),Math.round(tp.y),pt.matrixTransform({e:2}).x].join()", "4,2,5,6"),
            ("[c.r.baseVal.value, c.cx.baseVal.value, v.viewBox.baseVal.height, typeof c.getBBox, typeof v.querySelector('path').getTotalLength].join()", "4,1.5,20,function,function"),
            ("const t = c.transform.baseVal; t.numberOfItems + ' ' + t.consolidate().matrix", "2 matrix(2, 0, 0, 2, 3, 4)"),
            // What scripts do to the list ends up in the attribute.
            ("const g = document.createElementNS('http://www.w3.org/2000/svg', 'g'), l = g.transform.baseVal, t1 = v.createSVGTransform(); \
              t1.setTranslate(1, 2); l.appendItem(t1); t1.setTranslate(3, 4); const t2 = v.createSVGTransform(); t2.setScale(2, 2); l.appendItem(t2); \
              g.getAttribute('transform')", "translate(3 4) scale(2 2)"),
            ("l.removeItem(0) === t1 && g.getAttribute('transform')", "scale(2 2)"),
            ("t1.setTranslate(9, 9); g.setAttribute('transform', 'rotate(90, 5 6) skewX(45)'); t2.setScale(7, 7); \
              [l.numberOfItems, l.getItem(0).type, l.getItem(0).angle, l.getItem(1).type, l.getItem(1).matrix.c.toFixed(2), g.getAttribute('transform')].join()",
             "2,4,90,5,1.00,rotate(90, 5 6) skewX(45)"),
            ("try { l.getItem(2) } catch (e) { e.name }", "IndexSizeError"),
            ("try { t1.setScale(NaN, 1) } catch (e) { e.name }", "TypeError"),
            ("try { new SVGTransform() } catch (e) { e.name + (t1 instanceof SVGTransform) }", "TypeErrortrue"),
            ("String(new DOMMatrix([2, 0, 0, 4, 6, 8]).invertSelf())", "matrix(0.5, 0, 0, 0.25, -3, -2)"),
            ("document.createElementNS('http://www.w3.org/2000/svg', 'rect') instanceof SVGRectElement", "true"),
            ("SVGPathElement.prototype.hasOwnProperty('constructor') && 'getTotalLength' in SVGPathElement.prototype", "true"),
            ("try { new SVGPathElement() } catch (e) { e.name }", "TypeError"),
            // Lists that are arrays inside.
            ("[document.styleSheets instanceof StyleSheetList, document.styleSheets[0].cssRules instanceof CSSRuleList, document.styleSheets[0] instanceof CSSStyleSheet].join()", "true,true,true"),
            ("[...document.styleSheets[0].cssRules].map(r => r.constructor.name + r.type + (r.type === CSSRule.MEDIA_RULE)).join()", "CSSStyleRule1false,CSSMediaRule4true"),
            ("[f.elements instanceof HTMLFormControlsCollection, f.elements.length, f.elements.map(e => e.name).length, Array.isArray(f.elements.filter(() => 1)), s.options instanceof HTMLOptionsCollection, f.elements.q.files instanceof FileList].join()",
             "true,2,2,true,true,true"),
            ("[screen instanceof Screen, visualViewport instanceof VisualViewport, performance.mark('m') instanceof PerformanceEntry, navigator.plugins.length].join()", "true,true,true,0"),
            // Media tracks.
            ("[vid.textTracks.length, vid.textTracks[0].label, vid.textTracks[0].cues.length, vid.textTracks[0] === vid.firstChild.track, vid.HAVE_METADATA, HTMLMediaElement.HAVE_ENOUGH_DATA, vid.buffered.length].join()",
             "1,L,0,true,1,4,0"),
            ("const track = vid.addTextTrack('captions'); track.addCue(new VTTCue(2, 3, 'b')); track.addCue(new VTTCue(1, 2, 'a')); [...vid.textTracks[1].cues].map(c => c.text).join('')", "ab"),
        ],
    );
}

#[test]
fn every_interface_is_well_formed() {
    let (mut js, host) = page("");
    let source = "
        const bad = [];
        for (const name of Object.getOwnPropertyNames(window)) {
          if (!/^[A-Z]/.test(name)) continue;
          const v = window[name];
          if (typeof v !== 'function' || !v.prototype || name === 'Proxy') continue;
          if (['Image', 'Option', 'Audio', 'WebKitCSSMatrix', 'DOMMatrixReadOnly', 'WebKitMutationObserver'].includes(name)) continue;
          if (v.name !== name) bad.push('name ' + name + ' ' + v.name);
          if (v.prototype.constructor !== v) bad.push('constructor ' + name);
          if (/Element$|^SVG|^CSS|^Performance|List$|^HTML/.test(name) && Object.prototype.toString.call(v.prototype) !== `[object ${name}]`) bad.push('tag ' + name);
        }
        bad.join('; ')";
    assert_eq!(run(&mut js, source), "");
    assert!(host.0.borrow().errors.is_empty());
}

#[test]
fn documents_without_a_window() {
    let (mut js, _) = page("<p>here");
    check(
        &mut js,
        &[
            ("const d = new DOMParser().parseFromString('<p id=x class=c>1<p>2', 'text/html'); [d instanceof HTMLDocument, d instanceof Node, d.nodeType, d.body.children.length, d.getElementById('x').textContent, d.querySelectorAll('p').length].join()",
             "true,true,9,2,1,2"),
            ("const x = new DOMParser().parseFromString('<a><b>1</b></a>', 'application/xml'); [x instanceof XMLDocument, x instanceof HTMLDocument, x.documentElement.localName, String(x)].join()",
             "true,false,a,[object XMLDocument]"),
            ("document.cookie = 'k=v'; [d.cookie, d.forms.length, d.styleSheets.length, document.cookie].join()", ",0,0,k=v"),
            ("d.body.append('t'); d.documentElement.outerHTML", "<html><head></head><body><p id=\"x\" class=\"c\">1</p><p>2</p>t</body></html>"),
            ("document.implementation.createHTMLDocument('T').title", "T"),
        ],
    );
}

#[test]
fn workers_report_that_they_cannot_run() {
    let (mut js, host) = page("");
    run(&mut js, "var seen = ''; const w = new Worker('w.js'); w.onerror = (e) => { seen = e.type + e.message; e.preventDefault(); }; w.postMessage(1); w.terminate()");
    host.0.borrow_mut().now += 10.0;
    js.run_until_idle(std::time::Duration::from_secs(1));
    assert_eq!(run(&mut js, "seen"), "errorworkers are not supported");
    assert!(host.0.borrow().errors.is_empty());
}
