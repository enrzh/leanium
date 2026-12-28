//! Web IDL attributes belong to the interface and read the supplied receiver.
mod common;

use common::{check, page, run, TestHost};
use lean_js::JsRuntime;

#[test]
fn attributes_check_receivers_and_have_chrome_flags() {
    let host = TestHost::default();
    host.0.borrow_mut().draws = true;
    let doc = lean_dom::parse_html(
        b"<math></math><canvas></canvas><script type=text/plain>left</script>",
        None,
    );
    let mut js = JsRuntime::new(
        Default::default(),
        Box::new(host),
        doc,
        "https://example.com:8080/a/b?q=1#top",
    )
    .unwrap();
    let source = r#"
        const make = tag => document.createElement(tag), desc = Object.getOwnPropertyDescriptor;
        const wrong = (get, self) => {
          try { get.call(self) } catch (e) { return e instanceof TypeError && e.message === 'Illegal invocation' }
          return false;
        };
        const bad = [];
        function field(cls, key, self, writable = false) {
          const d = desc(cls.prototype, key);
          if (!d?.enumerable || !d.configurable || typeof d.get !== 'function' ||
              (typeof d.set === 'function') !== writable || !wrong(d.get, {}) ||
              !wrong(d.get, Object.create(cls.prototype)) ||
              Object.hasOwn(self, key) || d.get.call(self) !== self[key]) bad.push(cls.name + '.' + key);
        }
        field(Screen, 'width', screen);
        field(ScreenOrientation, 'angle', screen.orientation);
        field(VisualViewport, 'scale', visualViewport);
        field(Navigator, 'languages', navigator);
        field(HTMLElement, 'style', document.body, true);
        field(Document, 'defaultView', document);
        field(HTMLFrameElement, 'contentWindow', make('frame'));
        field(HTMLIFrameElement, 'contentWindow', make('iframe'));
        field(HTMLBodyElement, 'onload', document.body, true);
        field(HTMLFrameSetElement, 'onresize', make('frameset'), true);
        field(MathMLElement, 'onclick', document.querySelector('math'), true);
        field(HTMLScriptElement, 'textContent', document.querySelector('script'), true);
        field(PerformanceTiming, 'navigationStart', performance.timing);
        field(PerformanceNavigation, 'type', performance.navigation);
        field(PerformanceEntry, 'name', performance.mark('one'));
        field(PerformanceMark, 'detail', new PerformanceMark('two', {detail: 7}));
        field(PerformanceMeasure, 'detail', performance.measure('span'));
        field(TextMetrics, 'width', document.querySelector('canvas').getContext('2d').measureText('a'));
        field(ImageData, 'data', new ImageData(2, 1));
        field(Touch, 'identifier', new Touch({identifier: 4, target: document.body}));
        field(DOMRectReadOnly, 'x', new DOMRect(2));
        field(DOMRect, 'width', new DOMRect(), true);
        field(DOMPointReadOnly, 'z', new DOMPointReadOnly());
        field(DOMPoint, 'w', new DOMPoint(), true);
        field(MouseEvent, 'fromElement', new MouseEvent('mouseover', {relatedTarget: document.body}));
        field(PointerEvent, 'twist', new PointerEvent('pointerdown', {twist: 14}));
        field(WheelEvent, 'wheelDelta', new WheelEvent('wheel', {deltaY: 3}));
        field(VideoPlaybackQuality, 'totalVideoFrames', make('video').getVideoPlaybackQuality());
        bad.join()
    "#;
    assert_eq!(run(&mut js, source), "");
    check(
        &mut js,
        &[
            ("const a = new DOMRect(5, 0, -4), b = DOMRect.fromRect(a); b.x = 8; [a.left,b.left,desc(DOMRect.prototype,'x').get.call(a)].join()", "1,4,5"),
            ("class Fixed extends DOMRectReadOnly {} wrong(desc(DOMRect.prototype, 'x').get, new Fixed())", "true"),
            ("wrong(desc(DOMPoint.prototype, 'x').get, new DOMPointReadOnly())", "true"),
            ("const p = new PointerEvent('x',{twist:13}); wrong(desc(PointerEvent.prototype,'twist').get,new MouseEvent('x')) && p.twist === 13", "true"),
            ("new WheelEvent('wheel',{deltaY:4}).wheelDelta", "-4"),
            ("const fn = () => {}; document.body.onload = fn; window.onload === fn", "true"),
            ("const m = document.querySelector('math'); let clicks = 0; m.onclick = () => clicks++; m.dispatchEvent(new Event('click')); clicks", "1"),
            ("const s = make('script'); s.textContent = 'right'; desc(HTMLScriptElement.prototype,'textContent').get.call(s)", "right"),
            ("const t = make('div'); t.style = 'color:red'; desc(HTMLElement.prototype,'style').get.call(t) === t.style", "true"),
        ],
    );
}

#[test]
fn fetch_mixins_and_list_parents() {
    let (mut js, _) = page("<form><input type=file></form>");
    let source = r#"
        const d = Object.getOwnPropertyDescriptor;
        const r = new Response('body'), q = new Request('https://example.com/');
        const ok = [Request,Response].every(cls => {
          const proto = cls.prototype;
          const body = d(proto,'body');
          const wrong = cls === Response ? q : r;
          try { body.get.call(wrong); return false } catch(e) {
            if (!(e instanceof TypeError) || e.message !== 'Illegal invocation') return false;
          }
          return Object.getPrototypeOf(proto) === Object.prototype && body.enumerable && body.configurable &&
            d(proto,'bodyUsed').get.call(cls === Response ? r : q) === false &&
            ['text','json','blob','arrayBuffer','formData','bytes','textStream'].every(key => {
              const m = d(proto,key);
              return m.enumerable && m.configurable && m.writable && m.value.length === 0;
            });
        });
        ok && q.body === null && r.body instanceof ReadableStream &&
          [FileList,DOMRectList,DOMStringList,TouchList,StyleSheetList,CSSRuleList,TextTrackCueList,
            SVGTransformList,DataTransferItemList].every(c => Object.getPrototypeOf(c.prototype) === Object.prototype) &&
          document.forms[0].elements instanceof HTMLCollection && [...document.querySelector('input').files].length === 0 &&
          Object.getPrototypeOf(RadioNodeList.prototype) === NodeList.prototype &&
          Object.getPrototypeOf(TextTrackList.prototype) === EventTarget.prototype &&
          Object.getPrototypeOf(WebKitCSSMatrix.prototype) === DOMMatrixReadOnly.prototype &&
          !('invertSelf' in new DOMMatrixReadOnly()) && new DOMMatrixReadOnly().translate(2).e === 2
    "#;
    assert_eq!(run(&mut js, source), "true");
}

#[test]
fn svg_attributes_stay_live_when_page_methods_change() {
    let (mut js, _) = page("<svg viewBox='1 2 3 4'><use href='#a' x='6'/><symbol/><filter/></svg>");
    let source = r#"
        const root = document.querySelector('svg'), use = root.firstChild, symbol = use.nextSibling;
        const before = root.viewBox.baseVal, href = use.href, x = use.x, ratio = symbol.preserveAspectRatio;
        root.setAttribute('viewBox','5,6,7,8');
        use.setAttribute('href','#b');
        const read = Element.prototype.getAttribute;
        Element.prototype.getAttribute = Element.prototype.setAttribute = () => { throw Error('overridden') };
        root.lastChild.filterUnits.baseVal = 1;
        if (read.call(root.lastChild, 'filterUnits') !== 'userSpaceOnUse') throw Error('filter units');
        before.width = 12;
        ratio.baseVal.align = 2;
        ratio.baseVal.meetOrSlice = 2;
        x.baseVal.value = 9;
        const get = Object.getOwnPropertyDescriptor(SVGUseElement.prototype,'href').get;
        let illegal = false;
        try { get.call(symbol) } catch (e) { illegal = e instanceof TypeError && e.message === 'Illegal invocation' }
        [illegal,get.call(use) === href,href.animVal,read.call(root,'viewBox'),x.animVal.value,
         read.call(symbol,'preserveAspectRatio'),root.lastChild.width.baseVal.value].join()
    "#;
    assert_eq!(
        run(&mut js, source),
        "true,true,#b,5 6 12 8,9,xMinYMin slice,0"
    );
}
