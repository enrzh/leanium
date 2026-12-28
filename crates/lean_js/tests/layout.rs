//! Observers of layout, and scrolling, with a host that places elements where
//! their `data-box` attribute says.
#[macro_use]
mod common;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use common::*;
use lean_dom::{Document, NodeId};
use lean_js::{
    ClipArea, DomView, ElementLayout, JsConfig, JsError, JsHost, JsRuntime, LogLevel, ScrollBehavior,
    ScrollBox, ScrollIntoView,
};

#[derive(Default)]
struct Page {
    /// Of the viewport, and of the one element that scrolls.
    offsets: [[f64; 2]; 2],
    questions: usize,
    observer_questions: usize,
    told: Vec<String>,
    errors: Vec<String>,
    /// Answers with nonsense.
    broken: bool,
}

#[derive(Clone, Default)]
struct Layout(Rc<RefCell<Page>>);

fn attribute<'a>(doc: &'a Document, node: NodeId, name: &str) -> Option<&'a str> {
    let found = doc.attrs(node).find(|a| doc.atom_str(a.name) == name)?;
    doc.attr(node, found.name)
}

fn numbers(text: &str) -> [f64; 4] {
    let mut out = [0.0; 4];
    for (o, v) in out.iter_mut().zip(text.split(' ')) {
        *o = v.parse().unwrap_or(f64::NAN);
    }
    out
}

impl Layout {
    /// `x y w h`, moved by what scrolls it.
    fn place(&self, doc: &Document, node: NodeId) -> Option<[f64; 4]> {
        let mut r = numbers(attribute(doc, node, "data-box")?);
        let offsets = self.0.borrow().offsets;
        let inside = doc.ancestors(node).any(|a| a != node && attribute(doc, a, "data-clip").is_some());
        for (i, v) in r.iter_mut().take(2).enumerate() {
            *v -= offsets[0][i] + if inside { offsets[1][i] } else { 0.0 };
        }
        Some(r)
    }
}

impl JsHost for Layout {
    no_trusted_types!();
    fn log(&mut self, _: LogLevel, message: &str) {
        self.0.borrow_mut().told.push(message.to_owned());
    }
    fn uncaught(&mut self, error: &JsError) {
        self.0.borrow_mut().errors.push(error.message.clone());
    }
    fn observes_layout(&mut self) -> bool {
        true
    }
    fn layout_rect(&mut self, view: &DomView, node: NodeId) -> Option<[f64; 4]> {
        self.place(view.document, node)
    }
    fn computed_style(&mut self, view: &DomView, node: NodeId, property: &str) -> Option<String> {
        let own = attribute(view.document, node, &format!("data-{property}"));
        let initial = match property {
            "opacity" => "1",
            "position" => "static",
            "pointer-events" => "auto",
            "visibility" | "content-visibility" => "visible",
            _ => "none",
        };
        Some(own.unwrap_or(initial).to_owned())
    }
    fn element_layout(&mut self, view: &DomView, node: NodeId) -> Option<ElementLayout> {
        self.0.borrow_mut().questions += 1;
        if view.measuring_observers {
            self.0.borrow_mut().observer_questions += 1;
        }
        if self.0.borrow().broken {
            return Some(ElementLayout {
                bounds: [f64::NAN, f64::INFINITY, -1.0, f64::NAN],
                border_size: [f64::NAN; 2],
                content: [f64::NEG_INFINITY; 4],
                vertical: true,
            });
        }
        let bounds = self.place(view.document, node)?;
        Some(ElementLayout {
            bounds,
            border_size: match attribute(view.document, node, "data-inline") {
                Some(_) => [0.0; 2],
                None => [bounds[2], bounds[3]],
            },
            content: [1.0, 2.0, bounds[2] - 2.0, bounds[3] - 4.0],
            vertical: attribute(view.document, node, "data-vertical").is_some(),
        })
    }
    fn clipping_ancestor(&mut self, view: &DomView, node: NodeId) -> Option<NodeId> {
        if self.0.borrow().broken {
            return Some(node);
        }
        let doc = view.document;
        doc.ancestors(node)
            .find(|&a| a != node && attribute(doc, a, "data-clip").is_some())
    }
    fn clip_area(&mut self, view: &DomView, node: NodeId) -> Option<ClipArea> {
        attribute(view.document, node, "data-clip")?;
        let area = self.place(view.document, node)?;
        Some(ClipArea { area, scrolls: true })
    }
    fn scroll_box(&mut self, view: &DomView, node: Option<NodeId>) -> Option<ScrollBox> {
        let i = node.is_some() as usize;
        if node.is_some_and(|n| attribute(view.document, n, "data-clip").is_none()) {
            return Some(ScrollBox::default());
        }
        Some(ScrollBox {
            offset: self.0.borrow().offsets[i],
            content: [1000.0, 5000.4],
            client: [1.0, 2.0, 300.0, 200.0],
        })
    }
    fn scroll_to(&mut self, _: &DomView, node: Option<NodeId>, to: [f64; 2], how: ScrollBehavior) {
        let page = &mut *self.0.borrow_mut();
        page.offsets[node.is_some() as usize] = to.map(|v| v.clamp(0.0, 4000.0));
        page.told.push(format!("{to:?} {how:?}"));
    }
    fn scroll_into_view(&mut self, view: &DomView, node: NodeId, how: ScrollIntoView) {
        let id = view.document.id(node).map(|a| view.document.atom_str(a));
        self.0.borrow_mut().told.push(format!("{id:?} {how:?}"));
    }
}

fn start(html: &str) -> (JsRuntime, Layout) {
    let host = Layout::default();
    let doc = lean_dom::parse_html(html.as_bytes(), None);
    let js = JsRuntime::new(JsConfig::default(), Box::new(host.clone()), doc, "https://a.b/");
    let mut js = js.unwrap();
    run(
        &mut js,
        "var $ = (id) => document.getElementById(id); var log = [];
         var label = (e) => e.target.id; var take = () => log.splice(0).join(' ');
         var seen = (list) => log.push(...list.map((e) => label(e) + (e.isIntersecting ? '+' : '-') + e.intersectionRatio));
         var sized = (list) => log.push(...list.map((e) => label(e) + e.contentRect.width + 'x' + e.contentRect.height))",
    );
    (js, host)
}

fn frame(js: &mut JsRuntime) -> String {
    js.run_animation_frame();
    js.deliver_layout();
    js.run_until_idle(Duration::from_secs(1));
    run(js, "take()")
}

const LIST: &str = "<div id=s data-box='0 0 300 200' data-clip>
    <p id=a data-box='0 0 100 100'></p><p id=b data-box='0 150 100 100'></p>
    <p id=c data-box='0 250 100 100'></p></div><p id=d data-box='0 800 100 100'></p><p id=n></p>";

#[test]
fn intersections() {
    let (mut js, host) = start(LIST);
    assert!(!js.wants_layout_delivery() && !js.observes_layout());
    assert_eq!(frame(&mut js), "");
    run(&mut js, "var o = new IntersectionObserver(seen); for (const i of 'abcdn') o.observe($(i)); o.observe($('a'))");
    assert!(js.wants_layout_delivery());
    assert_eq!(frame(&mut js), "a+1 b+0.5 c-0 d-0 n-0");
    assert!(!js.wants_layout_delivery() && js.observes_layout());
    assert_eq!(frame(&mut js), "");
    host.0.borrow_mut().offsets = [[0.0, 100.0], [0.0, 0.0]];
    assert_eq!(frame(&mut js), "d+0.2");
    host.0.borrow_mut().offsets = [[0.0, 0.0], [0.0, 150.0]];
    assert_eq!(frame(&mut js), "a-0 c+1 d-0");
    // Touching counts, and so do empty boxes.
    run(&mut js, "$('b').dataset.box = '0 0 100 0'; $('a').dataset.box = '0 50 100 100'");
    assert_eq!(frame(&mut js), "a+0 b-0");
    run(&mut js, "$('b').dataset.box = '0 200 100 0'");
    assert_eq!(frame(&mut js), "b+1");
    // What has gone is out of sight.
    run(&mut js, "$('c').remove(); o.unobserve($('b')); $('b').remove()");
    assert_eq!(frame(&mut js), "c-0");
    run(&mut js, "o.disconnect()");
    assert!(!js.observes_layout());
    assert_eq!(frame(&mut js), "");
    assert!(host.0.borrow().errors.is_empty());
}

#[test]
fn video_enters_at_the_first_threshold() {
    let (mut js, host) = start("<video id=v data-box='0 730 100 100'></video>");
    run(&mut js, "new IntersectionObserver(seen, {threshold: 0.75}).observe($('v'))");
    assert_eq!(frame(&mut js), "v-0");
    host.0.borrow_mut().offsets[0][1] = 35.0;
    assert_eq!(frame(&mut js), "");
    host.0.borrow_mut().offsets[0][1] = 85.0;
    assert_eq!(frame(&mut js), "v+0.75");
    host.0.borrow_mut().offsets[0][1] = 35.0;
    assert_eq!(frame(&mut js), "v-0.25");
}

#[test]
fn intersection_options() {
    let (mut js, host) = start(LIST);
    run(
        &mut js,
        "var a = new IntersectionObserver(seen, { threshold: [1, 0.25, 0.5] }); a.observe($('b'));
         var m = new IntersectionObserver(seen, { rootMargin: '0px 0px 20%' }); m.observe($('d'));
         var r = new IntersectionObserver(seen, { root: $('s'), rootMargin: '50px 0px' });
         r.observe($('c')); r.observe($('d')); r.observe($('s'));
         var sm = new IntersectionObserver(seen, { scrollMargin: '100%' }); sm.observe($('c'));
         var low = new IntersectionObserver(seen, { threshold: 0.9 }); low.observe($('b'))",
    );
    assert_eq!(frame(&mut js), "b+0.5 d+0.64 c+0 d-0 s-0 c+1 b-0.5");
    host.0.borrow_mut().offsets[1][1] = 10.0;
    assert_eq!(frame(&mut js), "");
    host.0.borrow_mut().offsets[1][1] = 50.0;
    assert_eq!(frame(&mut js), "b+1 b+1");
    check(
        &mut js,
        &[
            ("[r.rootMargin, r.scrollMargin, a.thresholds, a.root, r.root.id, new IntersectionObserver(seen).thresholds, m.rootMargin].join()", "50px 0px 50px 0px,0px 0px 0px 0px,0.25,0.5,1,,s,0,0px 0px 20% 0px"),
            ("a.disconnect(); m.disconnect(); low.disconnect(); r.disconnect(); sm.disconnect(); var e; new IntersectionObserver((l) => { [e] = l }).observe($('a')); 0", "0"),
        ],
    );
    frame(&mut js);
    check(
        &mut js,
        &[
            ("!Object.hasOwn(e, 'target') && Object.getOwnPropertyDescriptor(IntersectionObserverEntry.prototype, 'target').get.call(e) === $('a')", "true"),
            ("[e.boundingClientRect.y, e.intersectionRect.height, e.rootBounds.width, e.time > 0, e.target.id, e.isVisible, e instanceof IntersectionObserverEntry].join()", "-50,50,1280,true,a,false,true"),
            ("var o = new IntersectionObserver(seen, { root: document }); o.observe($('a')); o.takeRecords().length", "0"),
            ("var bad = (f) => { try { f(); return 'ok' } catch (e) { return e.name } }; 0", "0"),
            ("bad(() => new IntersectionObserver(seen, { threshold: 2 }))", "RangeError"),
            ("bad(() => new IntersectionObserver(seen, { threshold: NaN }))", "TypeError"),
            ("bad(() => new IntersectionObserver(seen, { rootMargin: '1em' }))", "SyntaxError"),
            ("bad(() => new IntersectionObserver(seen, { rootMargin: '1px 1px 1px 1px 1px' }))", "SyntaxError"),
            ("bad(() => new IntersectionObserver(seen, { root: {} }))", "TypeError"),
            ("bad(() => o.observe(document))", "TypeError"),
            ("bad(() => new ResizeObserver())", "TypeError"),
            ("bad(() => new ResizeObserver(seen).observe($('a'), { box: 'x' }))", "TypeError"),
        ],
    );
}

#[test]
fn sizes() {
    let (mut js, host) = start(LIST);
    run(&mut js, "var o = new ResizeObserver(sized); o.observe($('a')); o.observe($('n')); var last; var q = new ResizeObserver((l) => { [last] = l }); q.observe($('b'), { box: 'border-box' })");
    assert!(js.wants_layout_delivery());
    assert_eq!(frame(&mut js), "a98x96 n0x0");
    assert_eq!(frame(&mut js), "");
    check(
        &mut js,
        &[
            ("!Object.hasOwn(last, 'contentRect') && Object.getOwnPropertyDescriptor(ResizeObserverEntry.prototype, 'contentRect').get.call(last) === last.contentRect", "true"),
            ("[last.contentRect.x, last.contentRect.y, last.contentRect.right].join()", "1,2,99"),
            ("[last.borderBoxSize, last.contentBoxSize, last.devicePixelContentBoxSize].map(([s]) => s.inlineSize + 'x' + s.blockSize).join()", "100x100,98x96,98x96"),
            ("last instanceof ResizeObserverEntry && last.borderBoxSize[0] instanceof ResizeObserverSize", "true"),
            ("$('b').dataset.vertical = ''; $('b').dataset.box = '0 0 40 50'; $('a').dataset.box = '9 9 100 100'; 0", "0"),
        ],
    );
    // Moving is not resizing.
    assert_eq!(frame(&mut js), "");
    assert_eq!(run(&mut js, "last.contentBoxSize[0].inlineSize"), "46");
    // Again with another box is news, with the same one is not.
    run(&mut js, "o.observe($('a'), { box: 'border-box' })");
    assert_eq!(frame(&mut js), "a98x96");
    run(&mut js, "o.observe($('a'), { box: 'border-box' })");
    assert_eq!(frame(&mut js), "");
    run(&mut js, "$('a').remove()");
    assert_eq!(frame(&mut js), "a0x0");
    assert!(host.0.borrow().errors.is_empty());
}

#[test]
fn resizing_while_observing_ends() {
    let (mut js, host) = start("<div id=a data-box='0 0 9 9'><div id=b data-box='0 0 9 9'></div></div>");
    run(
        &mut js,
        "var errors = 0; onerror = (m) => { errors += m.includes('ResizeObserver loop') };
         var grow = (e, by) => { const n = e.dataset.box.split(' '); n[2] = +n[2] + by; e.dataset.box = n.join(' ') };
         var o = new ResizeObserver((l) => { sized(l); for (const { target } of l) if (target.id === 'a' && l.length < 2) grow($('b'), 1) });
         o.observe($('a')); o.observe($('b'))",
    );
    assert_eq!(frame(&mut js), "a7x5 b7x5");
    // A parent may change its child in the same frame.
    run(&mut js, "grow($('a'), 1)");
    assert_eq!(frame(&mut js), "a8x5 b8x5");
    assert_eq!(run(&mut js, "errors"), "0");
    // One that changes itself is heard once per frame.
    run(&mut js, "o.disconnect(); o = new ResizeObserver((l) => { sized(l); grow($('a'), 1) }); o.observe($('a'))");
    assert_eq!(frame(&mut js), "a8x5");
    assert_eq!(run(&mut js, "errors"), "1");
    assert!(js.wants_layout_delivery());
    assert_eq!(frame(&mut js), "a9x5");
    // Harmless, so the host does not hear of it.
    assert!(host.0.borrow().errors.is_empty());
}

#[test]
fn scrolling() {
    let (mut js, host) = start(LIST);
    let cases: &[(&str, &str, &str)] = &[
        ("scrollTo(5, 70); [scrollX, scrollY, pageYOffset, document.documentElement.scrollTop].join()", "5,70,70,70", "[5.0, 70.0] Auto"),
        ("scrollBy({ top: 30, behavior: 'smooth' }); scrollY", "100", "[5.0, 100.0] Smooth"),
        ("scroll({ left: 1, behavior: 'instant' }); scrollX + scrollY", "101", "[1.0, 100.0] Instant"),
        ("scrollTo(NaN, Infinity); scrollY", "0", "[0.0, 0.0] Auto"),
        ("scrollTo(0, 1e300); scrollY", "4000", &format!("[0.0, {:?}] Auto", 1e300)),
        ("$('s').scrollTop = 40; [$('s').scrollTop, $('s').scrollLeft, scrollY].join()", "40,0,4000", "[0.0, 40.0] Auto"),
        ("$('s').scrollLeft = '7'; $('s').scrollLeft", "7", "[7.0, 40.0] Auto"),
        ("$('s').scrollBy(1, -50); [$('s').scrollLeft, $('s').scrollTop].join()", "8,0", "[8.0, -10.0] Auto"),
        ("$('s').scrollTo({ top: 3 }); $('s').scrollTop", "3", "[8.0, 3.0] Auto"),
        ("document.documentElement.scrollTop = 9; scrollY", "9", "[0.0, 9.0] Auto"),
        ("$('b').scrollIntoView(); 1", "1", "Some(\"b\") ScrollIntoView { block: Start, inline: Nearest, behavior: Auto }"),
        ("$('b').scrollIntoView(false); 1", "1", "Some(\"b\") ScrollIntoView { block: End, inline: Nearest, behavior: Auto }"),
        ("$('b').scrollIntoView({ block: 'center', inline: 'end', behavior: 'smooth' }); 1", "1", "Some(\"b\") ScrollIntoView { block: Center, inline: End, behavior: Smooth }"),
    ];
    for (source, want, told) in cases {
        assert_eq!(run(&mut js, source), *want, "{source}");
        assert_eq!(host.0.borrow_mut().told.pop().as_deref(), Some(*told), "{source}");
    }
    check(
        &mut js,
        &[
            ("scrollTo(); document.createElement('p').scrollTop = 5; document.createElement('p').scrollIntoView(); 1", "1"),
            ("try { scrollTo(5) } catch (e) { e.name }", "TypeError"),
            ("var s = $('s'); [s.clientLeft, s.clientTop, s.clientWidth, s.clientHeight, s.scrollWidth, s.scrollHeight].join()", "1,2,300,200,1000,5000"),
            ("[...'abn'].map((i) => $(i).checkVisibility()).join()", "true,true,false"),
            ("$('a').dataset.visibility = 'hidden'; $('s').dataset.opacity = '0'; $('a').checkVisibility()", "true"),
            ("[$('a').checkVisibility({ visibilityProperty: true }), $('b').checkVisibility({ checkVisibilityCSS: true }), $('b').checkVisibility({ checkOpacity: true }), $('d').checkVisibility({ opacityProperty: true })].join()", "false,true,false,true"),
            // Pages may replace it.
            ("scrollX = 'mine'; scrollX", "mine"),
        ],
    );
    assert!(host.0.borrow().told.is_empty());
}

#[test]
fn hostile_observers() {
    let (mut js, host) = start("<div id=a data-box='0 0 9 9'></div>");
    // Hosts may be wrong about anything.
    host.0.borrow_mut().broken = true;
    run(&mut js, "var o = new IntersectionObserver(seen, { rootMargin: '-1e308px', scrollMargin: '1e308%' }); o.observe($('a')); var q = new ResizeObserver(sized); q.observe($('a'))");
    frame(&mut js);
    host.0.borrow_mut().broken = false;
    // Each callback makes more to observe, or takes it all away.
    run(&mut js, "o.disconnect(); q.disconnect(); var n = 0;
        var r = new ResizeObserver(() => { for (let i = 0; i < 20 && n < 3000; i++, n++) { const e = document.createElement('p'); e.dataset.box = `0 0 ${n} 9`; $('a').append(e); r.observe(e) } if (n > 2000) { r.disconnect(); $('a').textContent = '' } }); r.observe($('a'))");
    for _ in 0..200 {
        frame(&mut js);
    }
    assert!(!js.observes_layout());
    // Unobserved from the middle and from callbacks, in any order.
    run(&mut js, "for (let i = 0; i < 5000; i++) { const e = document.createElement('p'); e.dataset.box = '0 0 5 5'; $('a').append(e) }
        var got = 0; var io = new IntersectionObserver((l) => { for (const e of l) { got++; io.unobserve(e.target) } }); for (const e of $('a').children) io.observe(e)");
    frame(&mut js);
    assert_eq!(run(&mut js, "got"), "5000");
    assert!(!js.observes_layout());
    // Many observers, and targets that are collected.
    run(&mut js, "for (const e of $('a').children) { new IntersectionObserver(seen).observe(e); new ResizeObserver(sized).observe(e) }");
    frame(&mut js);
    run(&mut js, "$('a').textContent = ''; 0");
    js.collect_garbage();
    assert!(!js.observes_layout());
    host.0.borrow_mut().questions = 0;
    assert_eq!(frame(&mut js), "");
    assert_eq!(host.0.borrow().questions, 0);
    assert!(host.0.borrow().errors.is_empty(), "{:?}", host.0.borrow().errors);
    // A callback that throws does not keep the others from running.
    run(&mut js, "new ResizeObserver(() => { throw new Error('mine') }).observe($('a')); new ResizeObserver(sized).observe($('a'))");
    assert_eq!(frame(&mut js), "a7x5");
    assert_eq!(host.0.borrow().errors.len(), 1);
}

#[test]
fn without_layout_each_target_is_reported_once() {
    let (mut js, _) = page("<p id=a></p><p id=b></p>");
    run(&mut js, "var log = []; var o = new IntersectionObserver((l) => log.push(l.length + String(l[0].isIntersecting))); o.observe(a); o.observe(b); o.observe(a); var r = new ResizeObserver((l) => log.push('r' + l.length)); r.observe(a)");
    js.deliver_layout();
    js.run_until_idle(Duration::from_secs(1));
    assert_eq!(run(&mut js, "log.join()"), "2true,r1");
    assert_eq!(run(&mut js, "scrollTo(0, 5); a.scrollTop = 5; a.scrollIntoView(); a.scrollTop + scrollY"), "0");
}

#[test]
fn offsets_count_from_the_offset_parent() {
    let (mut js, layout) = start(
        "<html data-box='0 0 800 2000'><body data-box='8 8 784 1900'>
         <p id=a data-box='8 50 100 20'></p>
         <div id=r data-box='20 100 300 300' data-position=relative data-clip=1>
           <p id=b data-box='31 112 50 20'></p>
           <table id=t data-box='40 200 90 90'><tr><td id=c data-box='42 203 40 40'><i id=d data-box='45 210 9 9'></i>
             <i id=e data-box='45 210 9 9' data-position=absolute></i></table>
           <b id=f data-box='5 6 7 8' data-position=fixed></b>
           <s id=g></s>
         </div>
         <div id=m data-box='0 500 10 10' data-transform='matrix(1, 0, 0, 1, 0, 0)'><b id=h data-box='3 507 1 1' data-position=fixed></b></div>
         <div id=v data-box='1 2 30.6 40.4' data-vertical=1></div><u id=u data-box='1 2 12 18' data-inline=1></u>",
    );
    let probe = "o = (id) => { const e = document.getElementById(id); return [e.offsetParent?.id || e.offsetParent?.localName, e.offsetLeft, e.offsetTop].join() }; 1";
    check(
        &mut js,
        &[
            (probe, "1"),
            ("o('a')", "body,8,50"),
            // Less the border of 1 and 2.
            ("o('b')", "r,10,10"),
            ("o('c')", "t,2,3"),
            ("o('d')", "c,3,7"),
            ("o('e')", "r,24,108"),
            ("o('f')", ",5,6"),
            ("o('g')", ",0,0"),
            ("o('h')", "m,3,7"),
            ("[document.body, document.documentElement].map((e) => [e.offsetParent, e.offsetLeft, e.offsetTop].join()).join('|')", ",0,0|,0,0"),
            ("[v.offsetWidth, v.offsetHeight].join()", "40,31"),
            ("[u.offsetWidth, u.offsetHeight].join()", "12,18"),
            ("n = document.createElement('p'); [n.offsetParent, n.offsetTop, n.offsetWidth].join()", ",0,0"),
        ],
    );
    // Scrolling changes nothing but for what is fixed.
    let before = run(&mut js, "['a', 'b', 'c', 'd', 'e'].map(o).join('|')");
    layout.0.borrow_mut().offsets = [[0.0, 70.0], [3.0, 40.0]];
    assert_eq!(run(&mut js, "['a', 'b', 'c', 'd', 'e'].map(o).join('|')"), before);
}

/// Deep trees and nonsense from the host.
#[test]
fn offsets_of_the_hostile() {
    let (mut js, layout) = start("<body><div id=d data-box='0 0 1 1'></div>");
    let deep = "let e = d; for (let i = 0; i < 20000; i++) { const n = document.createElement('p'); e.append(n); e = n } e.setAttribute('data-box', '1 2 3 4'); inner = e; e.offsetTop";
    assert_eq!(run(&mut js, deep), "2");
    layout.0.borrow_mut().broken = true;
    assert_eq!(run(&mut js, "inner.offsetWidth + inner.offsetParent.localName"), "0body");
}

#[test]
fn elements_at_a_place() {
    let (mut js, _) = start(
        "<html data-box='0 0 800 600'><body data-box='0 0 800 600'>
         <div id=a data-box='10 10 100 100'><p id=b data-box='20 20 10 10'></p></div>
         <i id=c data-box='20 20 50 50' data-pointer-events=none></i>",
    );
    check(
        &mut js,
        &[
            ("at = (x, y) => document.elementsFromPoint(x, y).map((e) => e.id || e.localName).join(); 1", "1"),
            ("at(25, 25)", "b,a,body,html"),
            ("at(500, 25) + '|' + at(-1, 5) + '|' + document.elementFromPoint(1e9, 5)", "body,html||null"),
            ("p = document.caretPositionFromPoint(12, 12); [p.offsetNode.id, p.offset].join()", "a,0"),
            ("try { document.elementFromPoint(NaN, 1) } catch (e) { e.name }", "TypeError"),
        ],
    );
}

#[test]
fn observer_measurement_ends_before_script_runs() {
    let (mut js, host) = start(LIST);
    run(
        &mut js,
        "new ResizeObserver(() => log.push($('a').offsetWidth)).observe($('a'))",
    );
    assert_eq!(frame(&mut js), "100");
    let page = host.0.borrow();
    assert!(page.observer_questions > 0);
    assert!(page.questions > page.observer_questions);
}
