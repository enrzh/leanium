//! Input from the host: typed events, the pointer, the focus, dialogs,
//! popovers and what custom elements tell about forms.

#[macro_use]
#[path = "common/free.rs"]
mod free;

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use lean_dom::NodeId;
use lean_js::{
    ChosenFile, DomView, EventData, EventOutcome, EventTarget, FormEntry, FormValue, JsConfig, JsError, JsHost,
    JsRuntime, KeyFields, Listening, LogLevel, Modifiers, MouseFields, PointerAction,
    PointerFields, PointerInput, PointerKind, PointerOutcome, TopLayerKind, Transfer,
    TransferAccess, TrustedEvent,
};

#[derive(Clone, Default)]
struct Host {
    errors: Rc<RefCell<Vec<String>>>,
    focus: Rc<RefCell<Vec<Option<NodeId>>>>,
    top: Rc<RefCell<Vec<usize>>>,
}

impl JsHost for Host {
    no_trusted_types!();
    fn log(&mut self, _: LogLevel, message: &str) {
        println!("{message}");
    }
    fn uncaught(&mut self, error: &JsError) {
        self.errors.borrow_mut().push(error.message.clone());
    }
    fn focus_changed(&mut self, view: &DomView, element: Option<NodeId>) {
        assert_eq!(view.focused(), element);
        self.focus.borrow_mut().push(element);
    }
    fn top_layer_changed(&mut self, view: &DomView, top: &[(NodeId, TopLayerKind)]) {
        assert_eq!(view.top_layer(), top);
        self.top.borrow_mut().push(top.len());
    }
}

#[test]
fn form_data_event_edits_are_copied_after_bubbling() {
    let mut p = Page::new(
        "<form id=f><input name=x value=a><input name=drop><button id=b name=go value=yes></button>
         <button name=other></button><input form=g name=outside></form>
         <form id=g><button id=foreign></button></form>",
    );
    p.run("let seen;
        const form = $('f'), pairs = d => new URLSearchParams(d).toString();
        form.addEventListener('formdata', e => {
            seen = e.formData;
            log.push(e instanceof FormDataEvent, e.target === form, e.bubbles, e.cancelable, pairs(seen));
            seen.set('x', 'edited'); seen.delete('drop');
        });
        document.addEventListener('formdata', e => e.formData.append('end', '1'));
        for (const b of [$('foreign'), form.querySelector('input')]) {
            try { new FormData(form, b) } catch (e) { log.push(e.name) }
        }
        const result = new FormData(form, $('b')); log.push(pairs(result))");
    assert_eq!(p.log(), "NotFoundError TypeError true true true false x=a&drop=&go=yes x=edited&go=yes&end=1");
    assert_eq!(p.run("seen.append('later', '2'); result.delete('x'); [seen !== result, pairs(result), pairs(seen)].join()"),
        "true,go=yes&end=1,x=edited&go=yes&end=1&later=2");
}

#[test]
fn form_data_construction_guard_is_per_form_and_released() {
    let mut p = Page::new("<form id=f><input name=x value=a></form><form id=g><input name=y value=b></form>");
    p.run("$('f').addEventListener('formdata', () => {
            try { new FormData($('f')) } catch (e) { log.push(e.name) }
            log.push(new FormData($('g')).get('y'));
        }, {once:true});
        new FormData($('f')); log.push(new FormData($('f')).get('x'))");
    assert_eq!(p.log(), "InvalidStateError b a");
}

struct Page {
    js: JsRuntime,
    host: Host,
}

impl Page {
    fn new(html: &str) -> Page {
        let host = Host::default();
        let doc = lean_dom::parse_html(format!("<!doctype html><body>{html}").as_bytes(), None);
        let url = "https://example.com/";
        let mut js = JsRuntime::new(JsConfig::default(), Box::new(host.clone()), doc, url).unwrap();
        js.eval(
            "var log = []; const $ = (id) => document.getElementById(id);
             const nameOf = (x) => (x === window ? 'window' : x === document ? 'document' : x?.id || x?.localName || String(x));
             const hear = (id, types, f = (e) => e.type) => { for (const t of types.split(' ')) (typeof id === 'string' ? $(id) : id).addEventListener(t, (e) => { log.push(f(e)); }); };",
            "setup.js",
        )
        .unwrap();
        Page { js, host }
    }

    #[track_caller]
    fn run(&mut self, source: &str) -> String {
        match self.js.eval(source, "test.js") {
            Ok(v) => v.to_string(),
            Err(e) => panic!("{}", e.message),
        }
    }

    fn turn(&mut self) {
        self.js.run_until_idle(Duration::from_millis(100));
    }

    /// What was logged since.
    fn log(&mut self) -> String {
        self.turn();
        assert_eq!(self.host.errors.borrow()[..], [] as [String; 0]);
        self.run("log.splice(0).join(' ')")
    }

    fn id(&self, id: &str) -> NodeId {
        self.js.with_document(|doc| {
            let mut found = None;
            let mut todo = vec![doc.root()];
            while let Some(n) = todo.pop() {
                if doc.id(n).is_some_and(|a| doc.atom_str(a) == id) {
                    found = Some(n);
                }
                todo.extend(doc.children(n));
                todo.extend(doc.shadow_root(n));
            }
            found.unwrap()
        })
    }

    fn fire(&mut self, id: &str, event: TrustedEvent) -> EventOutcome {
        let node = self.id(id);
        self.js.dispatch(node.into(), &event)
    }

    fn pointer(&mut self, action: PointerAction, id: &str, buttons: u16) -> PointerOutcome {
        self.point(action, id, buttons, PointerFields::default())
    }

    fn point(
        &mut self,
        action: PointerAction,
        id: &str,
        buttons: u16,
        pointer: PointerFields,
    ) -> PointerOutcome {
        let target = (!id.is_empty()).then(|| self.id(id));
        self.js.pointer(&PointerInput {
            action,
            target,
            mouse: MouseFields {
                client: (3.0, 4.0),
                // The secondary one if the main one is held.
                button: i16::from(buttons == 3 || (buttons == 1 && action == Up)) * 2,
                buttons,
                detail: 1,
                ..MouseFields::default()
            },
            pointer,
        })
    }
}

use PointerAction::{Cancel, Down, Leave, Move, Up};

#[test]
fn fields_arrive() {
    let mut page = Page::new("<div id=a><p id=b>x</div>");
    page.run("hear('a', 'click wheel keydown beforeinput compositionupdate toggle custom', (e) => { last = e; return e.constructor.name; }); var last;");
    let mouse = MouseFields {
        client: (10.0, 20.5),
        screen: (110.0, 120.0),
        movement: (1.0, -1.0),
        button: 1,
        buttons: 4,
        detail: 2,
        modifiers: Modifiers {
            shift: true,
            ..Modifiers::default()
        },
    };
    let pointer = PointerFields {
        pressure: 0.5,
        ..PointerFields::default()
    };
    page.fire(
        "b",
        TrustedEvent::new("click", EventData::Pointer(mouse, pointer)),
    );
    assert_eq!(
        page.run("JSON.stringify([last.isTrusted, last.target.id, last.clientX, last.clientY, last.screenX, last.movementY, last.button, last.buttons, last.detail, last.shiftKey, last.ctrlKey, last.which, last.pageX, last.x, last.offsetX, last.pointerId, last.pointerType, last.isPrimary, last.pressure, last.view === window, last.relatedTarget, last.bubbles, last.cancelable, last.composed, last.getModifierState('Shift')])"),
        r#"[true,"b",10,20.5,110,-1,1,4,2,true,false,2,10,10,10,1,"mouse",true,0.5,true,null,true,true,true,true]"#
    );
    let wheel = EventData::Wheel {
        mouse,
        delta: (0.0, 120.0, 0.0),
        mode: 1,
    };
    page.fire("b", TrustedEvent::new("wheel", wheel));
    assert_eq!(
        page.run(
            "[last.deltaY, last.deltaMode === WheelEvent.DOM_DELTA_LINE, last.clientX].join()"
        ),
        "120,true,10"
    );
    let key = KeyFields {
        key: "ä".to_owned(),
        code: "Quote".to_owned(),
        key_code: 222,
        repeat: true,
        ..KeyFields::default()
    };
    page.fire("b", TrustedEvent::new("keydown", EventData::Key(key)));
    assert_eq!(
        page.run("[last.key, last.code, last.keyCode, last.which, last.repeat, last.isComposing, last.altKey].join()"),
        "ä,Quote,222,222,true,false,false"
    );
    let input = EventData::Input {
        input_type: "insertText".to_owned(),
        data: Some("x".to_owned()),
        is_composing: true,
    };
    page.fire("b", TrustedEvent::new("beforeinput", input));
    assert_eq!(
        page.run("[last.inputType, last.data, last.isComposing, last.cancelable, last.getTargetRanges().length].join()"),
        "insertText,x,true,true,0"
    );
    let data = "かな".to_owned();
    page.fire(
        "b",
        TrustedEvent::new("compositionupdate", EventData::Composition { data }),
    );
    assert_eq!(page.run("last.data + last.cancelable"), "かなfalse");
    let toggle = EventData::Toggle {
        old_state: "closed".to_owned(),
        new_state: "open".to_owned(),
    };
    page.fire("a", TrustedEvent::new("toggle", toggle));
    assert_eq!(
        page.run("[last.oldState, last.newState, last.bubbles].join()"),
        "closed,open,false"
    );
    page.fire("a", TrustedEvent::new("custom", EventData::Plain));
    assert_eq!(
        page.log(),
        "PointerEvent WheelEvent KeyboardEvent InputEvent CompositionEvent ToggleEvent Event"
    );
    // Script cannot make trusted ones, nor get at the fields.
    assert_eq!(
        page.run("new PointerEvent('click', { isTrusted: true }).isTrusted"),
        "false"
    );
}

#[test]
fn prevented_or_not() {
    let mut page = Page::new("<div id=a onkeydown='return false'>x</div><p id=b>");
    let key = |name| TrustedEvent::new(name, EventData::Key(KeyFields::default()));
    assert!(page.fire("a", key("keydown")).default_prevented);
    assert!(!page.fire("b", key("keydown")).default_prevented);
    page.run("window.addEventListener('keyup', (e) => e.preventDefault()); $('b').addEventListener('input', (e) => e.preventDefault())");
    assert!(page.fire("b", key("keyup")).default_prevented);
    // Not possible for this one.
    let input = TrustedEvent::new("input", EventData::Plain);
    assert!(!page.fire("b", input).default_prevented);
    let doc = page.js.dispatch(EventTarget::Document, &key("keyup"));
    let window = page.js.dispatch(EventTarget::Window, &key("keyup"));
    assert!(doc.default_prevented && window.default_prevented);
}

#[test]
fn who_listens() {
    let mut page = Page::new("<div id=a>x</div>");
    assert_eq!(page.js.listening("wheel"), Listening::No);
    page.run(
        "addEventListener('wheel', (e) => { e.preventDefault(); log.push(e.defaultPrevented); })",
    );
    assert_eq!(page.js.listening("wheel"), Listening::Passive);
    let wheel = TrustedEvent::new("wheel", EventData::Plain);
    assert!(!page.fire("a", wheel.clone()).default_prevented);
    page.run("document.body.addEventListener('touchmove', () => 1); $('a').addEventListener('scroll', () => 1, { passive: true })");
    assert_eq!(page.js.listening("touchmove"), Listening::Passive);
    assert_eq!(page.js.listening("scroll"), Listening::Passive);
    page.run("document.addEventListener('wheel', (e) => e.preventDefault(), { passive: false })");
    assert_eq!(page.js.listening("wheel"), Listening::Active);
    assert!(page.fire("a", wheel).default_prevented);
    page.run("$('a').onclick = () => 1");
    assert_eq!(page.js.listening("click"), Listening::Active);
    let doc = lean_dom::parse_html(b"", None);
    page.js
        .replace_document(doc, "https://example.com/2")
        .unwrap();
    assert_eq!(page.js.listening("click"), Listening::No);
    page.run("addEventListener('click', () => 1)");
    assert_eq!(page.js.listening("click"), Listening::Active);
}

#[test]
fn the_way_of_a_mouse() {
    let mut page = Page::new("<div id=a><p id=b>x</p><p id=c>y</p></div>");
    page.run(
        "for (const id of ['a', 'b', 'c']) hear(id, 'mouseenter mouseleave pointerenter pointerleave', (e) => `${e.type}:${e.target.id}<${nameOf(e.relatedTarget)}`);
         hear(document, 'mouseover mouseout pointerover pointerout mousemove pointermove mousedown mouseup pointerdown pointerup', (e) => `${e.type}:${e.target.id}<${nameOf(e.relatedTarget)}/${e.button}`);",
    );
    let outcome = page.pointer(Move, "b", 0);
    assert_eq!(outcome.target, Some(page.id("b")));
    assert_eq!(
        page.log(),
        "pointerover:b<null/-1 pointerenter:a<null pointerenter:b<null \
         mouseover:b<null/0 mouseenter:a<null mouseenter:b<null pointermove:b<null/-1 mousemove:b<null/0"
    );
    page.pointer(Move, "c", 0);
    assert_eq!(
        page.log(),
        "pointerout:b<c/-1 pointerleave:b<c pointerover:c<b/-1 pointerenter:c<b \
         mouseout:b<c/0 mouseleave:b<c mouseover:c<b/0 mouseenter:c<b pointermove:c<null/-1 mousemove:c<null/0"
    );
    page.pointer(Move, "a", 0);
    assert_eq!(
        page.log(),
        "pointerout:c<a/-1 pointerleave:c<a pointerover:a<c/-1 \
         mouseout:c<a/0 mouseleave:c<a mouseover:a<c/0 pointermove:a<null/-1 mousemove:a<null/0"
    );
    page.pointer(Down, "b", 1);
    page.log();
    let outcome = page.pointer(Up, "c", 0);
    assert_eq!(outcome.click, Some(page.id("a")));
    page.log();
    // Something under it goes away; it is over what is there now.
    page.run("$('c').remove()");
    page.pointer(Move, "b", 0);
    assert_eq!(
        page.log(),
        "pointerover:b<null/-1 pointerenter:a<null pointerenter:b<null \
         mouseover:b<null/0 mouseenter:a<null mouseenter:b<null pointermove:b<null/-1 mousemove:b<null/0"
    );
    page.pointer(Leave, "", 0);
    assert_eq!(
        page.log(),
        "pointerout:b<null/-1 pointerleave:b<null pointerleave:a<null mouseout:b<null/0 mouseleave:b<null mouseleave:a<null"
    );
}

#[test]
fn buttons() {
    let mut page = Page::new("<div id=a>x</div>");
    page.run("hear('a', 'pointerdown pointerup pointermove mousedown mouseup mousemove', (e) => { if (e.type === stop) e.preventDefault(); return e.type; }); var stop;");
    page.pointer(Move, "a", 0);
    page.log();
    assert!(!page.pointer(Down, "a", 1).default_prevented);
    // Another one meanwhile is no new pointer.
    page.pointer(Down, "a", 3);
    page.pointer(Up, "a", 1);
    let outcome = page.pointer(Up, "a", 0);
    assert_eq!(outcome.click, Some(page.id("a")));
    assert_eq!(
        page.log(),
        "pointerdown mousedown pointermove mousedown pointermove mouseup pointerup mouseup"
    );
    page.run("stop = 'mousedown'");
    assert!(page.pointer(Down, "a", 1).default_prevented);
    page.pointer(Up, "a", 0);
    page.log();
    // Without the mouse events until all are up.
    page.run("stop = 'pointerdown'");
    assert!(page.pointer(Down, "a", 1).default_prevented);
    page.pointer(Move, "a", 1);
    assert!(page.pointer(Up, "a", 0).click.is_some());
    page.pointer(Move, "a", 0);
    assert_eq!(
        page.log(),
        "pointerdown pointermove pointerup pointermove mousemove"
    );
}

#[test]
fn captures() {
    let mut page = Page::new("<div id=a>x</div><div id=b>y</div>");
    page.run(
        "hear(document, 'pointerdown pointermove pointerup mousemove gotpointercapture lostpointercapture pointerover pointerout', (e) => `${e.type}:${nameOf(e.target)}`);
         $('a').onpointerdown = (e) => { $('a').setPointerCapture(e.pointerId); log.push($('a').hasPointerCapture(1)); };",
    );
    let outcome = page.pointer(Down, "a", 1);
    assert_eq!(outcome.capture, Some(page.id("a")));
    let outcome = page.pointer(Move, "b", 1);
    assert_eq!(outcome.target, Some(page.id("a")));
    let outcome = page.pointer(Up, "b", 0);
    assert_eq!((outcome.click, outcome.capture), (Some(page.id("a")), None));
    page.pointer(Move, "b", 0);
    assert_eq!(
        page.log(),
        "pointerover:a true pointerdown:a gotpointercapture:a pointermove:a mousemove:a pointerup:a \
         lostpointercapture:a pointerout:a pointerover:b pointermove:b mousemove:b"
    );
    // Given up, or lost with the element.
    page.run("$('a').onpointermove = (e) => $('a').releasePointerCapture(1)");
    page.pointer(Down, "a", 1);
    page.pointer(Move, "a", 1);
    page.pointer(Move, "b", 1);
    assert!(page.log().ends_with("pointermove:a mousemove:a lostpointercapture:a pointerout:a pointerover:b pointermove:b mousemove:b"));
    page.pointer(Up, "b", 0);
    page.run("$('a').onpointermove = null");
    page.pointer(Down, "a", 1);
    page.pointer(Move, "a", 1);
    page.log();
    page.run("$('a').remove()");
    page.pointer(Move, "b", 1);
    assert_eq!(
        page.log(),
        "lostpointercapture:document pointerover:b pointermove:b mousemove:b"
    );
    // Not for pointers that do not exist, or without a button.
    assert_eq!(
        page.run("var r = []; for (const f of [() => $('b').setPointerCapture(77), () => document.createElement('p').setPointerCapture(1)]) try { f(); r.push('no') } catch (e) { r.push(e.name) } r.join()"),
        "NotFoundError,InvalidStateError"
    );
    page.pointer(Up, "b", 0);
    page.run("$('b').setPointerCapture(1)");
    assert_eq!(page.pointer(Move, "b", 0).capture, None);
}

#[test]
fn fingers() {
    let mut page = Page::new("<div id=a>x</div><div id=b>y</div>");
    page.run("hear(document, 'pointerdown pointermove pointerup pointercancel mousemove mousedown mouseover gotpointercapture lostpointercapture pointerover pointerout', (e) => `${e.type}:${e.target.id}:${e.pointerId}`)");
    let finger = |id| PointerFields {
        id,
        kind: PointerKind::Touch,
        primary: id == 5,
        ..PointerFields::default()
    };
    page.point(Down, "a", 1, finger(5));
    page.point(Down, "b", 1, finger(6));
    assert_eq!(
        page.log(),
        "pointerover:a:5 pointerdown:a:5 pointerover:b:6 pointerdown:b:6"
    );
    page.point(Move, "b", 1, finger(5));
    let up = page.point(Up, "b", 0, finger(5));
    assert_eq!(up.click, Some(page.id("a")));
    assert_eq!(
        page.log(),
        "gotpointercapture:a:5 pointermove:a:5 pointerup:a:5 lostpointercapture:a:5 pointerout:a:5"
    );
    page.point(Cancel, "b", 0, finger(6));
    assert_eq!(
        page.log(),
        "gotpointercapture:b:6 pointercancel:b:6 lostpointercapture:b:6 pointerout:b:6"
    );
}

#[test]
fn listeners_that_take_things_away() {
    let mut page = Page::new("<div id=a><p id=b>x</p></div><div id=c>");
    page.run("$('a').addEventListener('pointerover', () => { $('a').innerHTML = ''; $('a').remove(); }); hear(document, 'pointermove mousemove mouseover', (e) => e.type)");
    page.pointer(Move, "b", 0);
    assert_eq!(page.log(), "");
    page.js.collect_garbage();
    page.pointer(Move, "c", 0);
    assert_eq!(page.log(), "mouseover pointermove mousemove");
    // Another document in the middle of a press.
    page.pointer(Down, "c", 1);
    let doc = lean_dom::parse_html(b"<p id=n>", None);
    page.js
        .replace_document(doc, "https://example.com/2")
        .unwrap();
    assert_eq!(page.pointer(Up, "n", 0).click, None);
}

const SHADOW: &str = "<div id=host><template shadowrootmode=closed><input id=in><b id=other>x</b><slot></slot></template><i id=light>y</i></div><input id=out>";

#[test]
fn closed_declarative_shadow_trees() {
    let mut page = Page::new("");
    page.run("document.body.setHTMLUnsafe('<p>')");
    let mut parser = lean_dom::HtmlParser::new(&Default::default(), &Default::default());
    parser.allow_shadow_roots(true);
    parser.feed(format!("<!doctype html><body>{SHADOW}").as_bytes());
    let doc = parser.finish();
    page.js
        .replace_document(doc, "https://example.com/s")
        .unwrap();
    page.run(
        "var log = []; const $ = (id) => document.getElementById(id);
         for (const t of ['click', 'mouseover', 'focus', 'focusin', 'blur', 'mouseenter']) document.addEventListener(t, (e) => { log.push(`${t}:${e.target.id}<${e.relatedTarget?.id ?? null}/${e.composedPath()[0].id}`); }, true);",
    );
    assert_eq!(page.run("$('host').shadowRoot"), "null");
    page.fire(
        "in",
        TrustedEvent::new("click", EventData::Mouse(MouseFields::default())),
    );
    assert_eq!(page.log(), "click:host<null/host");
    page.pointer(Move, "in", 0);
    assert_eq!(
        page.log(),
        "mouseover:host<null/host mouseenter:<null/ mouseenter:<null/ mouseenter:host<null/host"
    );
    // Within the tree, nobody outside hears of it.
    page.pointer(Move, "other", 0);
    assert_eq!(page.log(), "");
    page.pointer(Move, "out", 0);
    assert_eq!(page.log(), "mouseover:out<host/out mouseenter:out<host/out");

    let (inner, out) = (page.id("in"), page.id("out"));
    assert!(page.js.focus(Some(inner)));
    assert_eq!(page.js.focused(), Some(inner));
    assert_eq!(page.run("document.activeElement.id"), "host");
    assert_eq!(page.log(), "focus:host<null/host focusin:host<null/host");
    assert!(page.js.focus(Some(out)));
    assert_eq!(
        page.log(),
        "blur:host<out/host focus:out<host/out focusin:out<host/out"
    );
    assert_eq!(page.host.focus.borrow()[..], [Some(inner), None, Some(out)]);
}

#[test]
fn the_focus() {
    let mut page = Page::new("<input id=a><input id=b><p id=c>x</p><div id=d><button id=e>");
    page.run("hear(document, 'focusin focusout', (e) => `${e.type}:${e.target.id}<${nameOf(e.relatedTarget)}`); for (const i of ['a', 'b']) hear(i, 'focus blur', (e) => `${e.type}:${e.target.id}<${nameOf(e.relatedTarget)}/${document.activeElement.id}`)");
    let (a, b, c, e) = (page.id("a"), page.id("b"), page.id("c"), page.id("e"));
    page.run("$('a').focus()");
    assert_eq!(page.js.focused(), Some(a));
    assert!(page.js.focus(Some(b)));
    assert_eq!(
        page.log(),
        "focus:a<null/a focusin:a<null blur:a<b/ focusout:a<b focus:b<a/b focusin:b<a"
    );
    assert!(!page.js.focus(Some(c)));
    assert_eq!(page.js.focused(), Some(b));
    assert!(page.js.focus(None));
    assert_eq!(page.log(), "blur:b<null/ focusout:b<null");
    assert_eq!(page.run("document.activeElement === document.body"), "true");
    page.js.focus(Some(e));
    assert_eq!(page.run("[$('e').matches(':focus'), $('d').matches(':focus-within'), $('d').matches(':focus'), document.querySelector(':focus').id].join()"), "true,true,false,e");
    // It goes with its element, without events.
    page.log();
    page.run("$('d').remove()");
    assert_eq!((page.js.focused(), page.log()), (None, String::new()));
    assert_eq!(page.run("document.querySelector(':focus')"), "null");
    // A listener that moves it on.
    page.run("$('a').addEventListener('blur', () => $('b').focus())");
    page.js.focus(Some(a));
    page.run("document.body.insertAdjacentHTML('beforeend', '<input id=z>')");
    let z = page.id("z");
    assert!(!page.js.focus(Some(z)));
    assert_eq!(page.js.focused(), Some(b));
}

#[test]
fn drag_and_clipboard() {
    let mut page = Page::new("<div id=a draggable=true>x</div>");
    page.run(
        "var kept;
         $('a').addEventListener('dragstart', (e) => { kept = e.dataTransfer; kept.setData('text', 'hi'); kept.setData('text/html', '<b>hi'); kept.effectAllowed = 'copy'; });
         $('a').addEventListener('dragover', (e) => { log.push([...e.dataTransfer.types].join('+'), `(${e.dataTransfer.getData('text')})`); e.dataTransfer.setData('x', 'y'); e.dataTransfer.dropEffect = 'copy'; e.preventDefault(); });
         $('a').addEventListener('drop', (e) => { log.push(e.dataTransfer.getData('text/plain'), e.dataTransfer.dropEffect, e.clientX); });
         $('a').addEventListener('copy', (e) => { e.clipboardData.setData('text/plain', 'mine'); e.preventDefault(); });
         $('a').addEventListener('paste', (e) => { log.push(e.constructor.name, e.clipboardData.getData('text'), e.clipboardData instanceof DataTransfer); });",
    );
    let mouse = MouseFields {
        client: (7.0, 0.0),
        ..MouseFields::default()
    };
    let drag = |page: &mut Page, name, transfer: Transfer, access| {
        page.fire(
            "a",
            TrustedEvent::new(name, EventData::Drag(mouse, transfer, access)),
        )
    };
    let start = drag(
        &mut page,
        "dragstart",
        Transfer::default(),
        TransferAccess::Write,
    );
    let content = start.transfer.unwrap();
    assert_eq!(
        content.items,
        [
            ("text/plain".to_owned(), "hi".to_owned()),
            ("text/html".to_owned(), "<b>hi".to_owned())
        ]
    );
    assert_eq!(content.effect_allowed, "copy");
    // It is of no use afterwards.
    assert_eq!(page.run("kept.getData('text') + kept.types.length"), "0");
    let over = drag(
        &mut page,
        "dragover",
        content.clone(),
        TransferAccess::Types,
    );
    assert!(over.default_prevented);
    let over = over.transfer.unwrap();
    assert_eq!(
        (over.drop_effect.as_str(), &over.items),
        ("copy", &content.items)
    );
    assert_eq!(page.log(), "text/plain+text/html ()");
    drag(&mut page, "drop", over, TransferAccess::Read);
    assert_eq!(page.log(), "hi copy 7");
    // Nobody listens: nothing is lost.
    let end = drag(&mut page, "dragend", content.clone(), TransferAccess::Types);
    assert_eq!(end.transfer, Some(content.clone()));
    let copy = EventData::Clipboard(Transfer::default(), TransferAccess::Write);
    let copy = page.fire("a", TrustedEvent::new("copy", copy));
    assert!(copy.default_prevented);
    let copied = copy.transfer.unwrap();
    assert_eq!(copied.items, [("text/plain".to_owned(), "mine".to_owned())]);
    page.fire(
        "a",
        TrustedEvent::new("paste", EventData::Clipboard(copied, TransferAccess::Read)),
    );
    assert_eq!(page.log(), "ClipboardEvent mine true");
}

/// Before the drop a page learns how many files there are and of which type, and nothing else.
#[test]
fn dropped_files() {
    let mut page = Page::new("<div id=a draggable=true>x</div><img id=i><a id=l href=x>y</a><a id=n>z</a>");
    assert_eq!(page.run("['a', 'i', 'l', 'n'].map((id) => $(id).draggable).join()"), "true,true,true,false");
    page.run(
        "const look = (e) => { const t = e.dataTransfer, i = t.items[0]; log.push(e.type, t.types.join('+'), t.files.length, t.files[0]?.name, t.items.length, i.kind, i.type, i.getAsFile()?.size, i.webkitGetAsEntry()?.fullPath); };
         $('a').addEventListener('dragenter', look); $('a').addEventListener('drop', look);
         $('a').addEventListener('dragstart', (e) => { const t = e.dataTransfer; t.effectAllowed = 'nonsense'; t.dropEffect = 'copyMove'; t.setDragImage($('i'), 3, 4); });",
    );
    let file = ChosenFile { id: 5, name: "/home/a.txt".into(), size: 9, mime: "text/plain".into(), modified: 1.0 };
    let files = Transfer { files: vec![file.clone()], ..Transfer::default() };
    let fire = |page: &mut Page, name, transfer: Transfer, access| {
        page.fire("a", TrustedEvent::new(name, EventData::Drag(MouseFields::default(), transfer, access))).transfer.unwrap()
    };
    fire(&mut page, "dragenter", files.clone(), TransferAccess::Types);
    assert_eq!(page.log(), "dragenter Files 0  1 file text/plain  ");
    let after = fire(&mut page, "drop", files, TransferAccess::Read);
    assert_eq!(page.log(), "drop Files 1 a.txt 1 file text/plain 9 /a.txt");
    assert_eq!(after.files, [file]);
    let inside = |id, name: &str| ChosenFile { id, name: name.into(), size: 1, mime: String::new(), modified: 1.0 };
    let folder = Transfer { files: vec![inside(6, "in/a.txt"), inside(7, "b.txt"), inside(8, "in/deep/c.txt")], ..Transfer::default() };
    page.run(
        "$('a').addEventListener('drop', (e) => {
           const t = e.dataTransfer, folder = t.items[0].webkitGetAsEntry(), reader = folder.createReader();
           log.push([...t.files].map((f) => f.name), folder.isDirectory, folder.isFile, t.items[1].webkitGetAsEntry().isFile);
           reader.readEntries((all) => { log.push(all.map((x) => x.fullPath + x.isFile)); reader.readEntries((rest) => log.push(rest.length)); });
           folder.getFile('deep/c.txt', {}, (x) => { x.file((f) => log.push(f.webkitRelativePath, f.name)); x.getParent((up) => log.push(up.fullPath)); });
           folder.getDirectory('/in/a.txt', {}, () => log.push('no'), (e) => log.push(e.name));
           folder.getFile('../../x', {}, () => log.push('no'), (e) => log.push(e.name));
         }, { once: true }); log.length = 0",
    );
    fire(&mut page, "drop", folder, TransferAccess::Read);
    page.turn();
    let said = page.log();
    for part in ["in,b.txt true false true", "/in/a.txttrue,/in/deepfalse", "in/deep/c.txt c.txt", "/in/deep", "TypeMismatchError", "NotFoundError"] {
        assert!(said.contains(part), "{part}: {said}");
    }
    let start = fire(&mut page, "dragstart", Transfer::default(), TransferAccess::Write);
    assert_eq!((start.effect_allowed.as_str(), start.drop_effect.as_str()), ("uninitialized", "none"));
    assert_eq!(start.image, Some((page.id("i"), 3.0, 4.0)));
}

#[test]
fn modal_dialogs() {
    let mut page =
        Page::new("<button id=b>x</button><dialog id=d><p>y</p><input id=i></dialog><dialog id=e>");
    page.run("$('b').focus(); hear('d', 'beforetoggle toggle close cancel', (e) => e.type + (e.newState ? `:${e.oldState}>${e.newState}` : ''))");
    page.run("$('d').showModal()");
    let (d, e) = (page.id("d"), page.id("e"));
    assert_eq!(page.js.top_layer(), [(d, TopLayerKind::Modal)]);
    assert_eq!(page.run("[$('d').open, $('d').matches(':modal'), $('e').matches(':modal'), document.activeElement.id].join()"), "true,true,false,i");
    assert_eq!(page.log(), "beforetoggle:closed>open toggle:closed>open");
    page.run("$('e').showModal(); $('d').showModal();");
    assert_eq!(
        page.js.top_layer(),
        [(d, TopLayerKind::Modal), (e, TopLayerKind::Modal)]
    );
    assert!(page.js.close_request());
    assert_eq!(page.js.top_layer(), [(d, TopLayerKind::Modal)]);
    page.run("$('d').addEventListener('cancel', (e) => e.preventDefault(), { once: true })");
    assert!(page.js.close_request());
    assert_eq!(page.js.top_layer().len(), 1);
    page.log();
    page.run("$('d').close('done')");
    assert_eq!(page.run("[$('d').open, $('d').returnValue, $('d').matches(':modal'), document.activeElement.id].join()"), "false,done,false,b");
    assert_eq!(
        page.log(),
        "beforetoggle:open>closed toggle:open>closed close"
    );
    assert!(!page.js.close_request());
    assert_eq!(page.host.top.borrow()[..], [1, 2, 1, 0]);
    let errors = "var r = []; const n = (f) => { try { f(); r.push('ok') } catch (e) { r.push(e.name) } };
        n(() => document.createElement('dialog').showModal()); $('d').show(); n(() => $('d').showModal()); n(() => $('d').show()); $('d').close(); n(() => $('d').close()); r.join()";
    assert_eq!(
        page.run(errors),
        "InvalidStateError,InvalidStateError,ok,ok"
    );
    // It leaves with its element.
    page.run("$('d').showModal(); $('d').remove()");
    assert_eq!(page.js.top_layer(), []);
    page.run("$('e').showModal(); document.body.innerHTML = ''");
    assert_eq!(page.js.top_layer(), []);
}

#[test]
fn details_tell_when_script_opens_them() {
    let mut page = Page::new("<details id=a name=n>1</details><details id=b name=n>2</details><details id=c>3</details>");
    page.run("for (const i of ['a', 'b', 'c']) hear(i, 'toggle', (e) => e.target.id + e.oldState + e.newState)");
    page.run("$('a').open = true; $('a').open = true; $('c').setAttribute('open', 'x'); $('c').setAttribute('open', 'y')");
    assert_eq!(page.log(), "aclosedopen cclosedopen");
    page.run("$('b').open = true");
    assert_eq!(page.run("[$('a').open, $('b').open, $('c').open].join()"), "false,true,true");
    assert_eq!(page.log(), "bclosedopen aopenclosed");
}

#[test]
fn a_form_closes_its_dialog() {
    let mut page = Page::new(
        "<dialog id=d><form id=f method=dialog><button id=b value=yes>x</button></form></dialog><form id=g><button id=h formmethod=dialog>y</button></form>",
    );
    page.run("$('d').showModal(); $('f').requestSubmit($('b'))");
    assert_eq!(page.run("[$('d').open, $('d').returnValue].join()"), "false,yes");
    page.run("$('d').showModal(); $('f').addEventListener('submit', (e) => e.preventDefault(), { once: true }); $('f').requestSubmit()");
    assert_eq!(page.run("$('d').open"), "true");
    page.run("$('f').submit(); $('g').requestSubmit($('h'))");
    assert_eq!(page.run("[$('d').open, $('d').returnValue].join()"), "false,yes");
}

#[test]
fn popovers() {
    let mut page = Page::new(
        "<button id=b popovertarget=p>x</button><div popover id=p>1<button id=c popovertarget=q popovertargetaction=show>y</button></div>
         <div popover=auto id=q>2</div><div popover=manual id=m>3</div><div popover id=z>4</div><p id=o>out</p>",
    );
    page.run(
        "for (const i of ['p', 'q', 'm', 'z']) hear(i, 'toggle', (e) => e.target.id + e.newState)",
    );
    let [b, c, p, q, m, z, o] = ["b", "c", "p", "q", "m", "z", "o"].map(|i| page.id(i));
    assert!(page.js.activate(b));
    assert_eq!(page.js.top_layer(), [(p, TopLayerKind::AutoPopover)]);
    assert_eq!(
        page.run("[$('p').matches(':popover-open'), $('q').matches(':popover-open')].join()"),
        "true,false"
    );
    // Opened from inside, it is a child.
    assert!(page.js.activate(c));
    page.run("$('m').showPopover()");
    assert_eq!(page.js.top_layer().len(), 3);
    page.js.light_dismiss(Some(q));
    assert_eq!(page.js.top_layer().len(), 3);
    page.js.light_dismiss(Some(p));
    assert_eq!(
        page.js.top_layer(),
        [
            (p, TopLayerKind::AutoPopover),
            (m, TopLayerKind::ManualPopover)
        ]
    );
    // One that has nothing to do with it closes it.
    page.run("$('z').showPopover()");
    assert_eq!(
        page.js.top_layer(),
        [
            (m, TopLayerKind::ManualPopover),
            (z, TopLayerKind::AutoPopover)
        ]
    );
    assert!(page.js.close_request());
    assert!(!page.js.close_request());
    page.js.light_dismiss(Some(o));
    assert_eq!(page.js.top_layer(), [(m, TopLayerKind::ManualPopover)]);
    assert_eq!(page.run("[$('m').togglePopover(), $('m').togglePopover(), $('m').togglePopover(true), $('m').togglePopover(false)].join()"), "false,true,true,false");
    page.log();
    assert!(page.js.activate(b) && page.js.activate(b));
    // Changes in one task make one event.
    assert_eq!(page.log(), "pclosed");
    assert!(!page.js.activate(o));
    let errors = "r = []; const n = (f) => { try { f(); r.push('ok') } catch (e) { r.push(e.name) } }; var r;
        n(() => $('o').showPopover()); n(() => $('p').hidePopover()); n(() => { const d = document.createElement('p'); d.popover = ''; d.showPopover(); });
        $('p').addEventListener('beforetoggle', (e) => e.preventDefault(), { once: true }); n(() => $('p').showPopover()); r.push($('p').matches(':popover-open')); r.join()";
    assert_eq!(
        page.run(errors),
        "NotSupportedError,ok,InvalidStateError,ok,false"
    );
}

#[test]
fn commands() {
    let mut page = Page::new("<button id=a commandfor=d command=show-modal>x</button><button id=b commandfor=d command=close value=v>x</button><button id=c commandfor=d command=--own>x</button><dialog id=d>");
    page.run("hear('d', 'command', (e) => `${e.command}:${e.source.id}`)");
    let [a, b, c] = ["a", "b", "c"].map(|i| page.id(i));
    assert!(page.js.activate(a));
    assert_eq!(page.js.top_layer().len(), 1);
    assert!(page.js.activate(b) && page.js.activate(c));
    assert_eq!(page.run("$('d').open + $('d').returnValue"), "falsev");
    assert_eq!(page.log(), "show-modal:a close:b --own:c");
}

#[test]
fn selection_change_queues_one_bubbling_select() {
    let mut page = Page::new("<input id=x value=abcd>");
    page.run("document.addEventListener('select', e => log.push([e.target.id, e.isTrusted, e.cancelable].join())); x.select(); x.select()");
    // `Page::log` would let the event come.
    assert_eq!(page.run("log.length + ''"), "0");
    page.turn();
    assert_eq!(page.log(), "x,true,false");
}

#[test]
fn invoker_reflection_tracks_attribute_writes() {
    let mut page = Page::new("<input type=button id=i><button id=b></button><div id=p popover></div>");
    assert_eq!(page.run("const i = $('i'); i.popoverTargetElement = $('p'); i.popoverTargetAction = 'ShOw'; i.popoverTargetAction"), "show");
    let input = page.id("i");
    assert!(page.js.activate(input));
    assert_eq!(page.js.top_layer().len(), 1);
    assert_eq!(page.run("i.setAttribute('popovertarget', ''); i.popoverTargetElement === null"), "true");
    assert_eq!(page.run("const b = $('b'); b.command = 'ClOsE'; const c = b.command; b.command = '--MyEvent'; c + b.command"), "close--MyEvent");
    assert_eq!(page.run("b.commandForElement = $('p'); hear('p', 'command', e => e.command); b.click(); b.type"), "button");
    assert_eq!(page.log(), "--MyEvent");
    assert_eq!(page.run("b.command = 'other'; b.command"), "");
}

#[test]
fn invoker_elements_and_closedby() {
    let mut page = Page::new("<button id=b>x</button><input id=i type=text popovertarget=p><div popover id=p>1</div><dialog id=d closedby=any>x</dialog><p id=o>out</p>");
    assert_eq!(
        page.run("$('b').popoverTargetElement = $('p'); [$('b').getAttribute('popovertarget'), $('b').popoverTargetElement === $('p'), $('i').popoverTargetElement === $('p')].join()"),
        ",true,true"
    );
    let [b, i, d, o] = ["b", "i", "d", "o"].map(|id| page.id(id));
    assert!(!page.js.activate(i));
    assert!(page.js.activate(b));
    assert_eq!(page.js.popover_invokers().len(), 1);
    // A click on the button leaves it to the button.
    page.js.light_dismiss(Some(b));
    assert_eq!(page.js.top_layer().len(), 1);
    page.js.light_dismiss(Some(o));
    assert_eq!((page.js.top_layer().len(), page.js.popover_invokers().len()), (0, 0));
    assert_eq!(page.run("[$('d').closedBy, $('d').open].join()"), "any,false");
    page.run("$('d').show()");
    page.js.light_dismiss(Some(d));
    assert_eq!(page.run("$('d').open"), "true");
    page.js.light_dismiss(Some(o));
    assert_eq!(page.run("$('d').open"), "false");
    page.run("$('d').setAttribute('open', '')");
    assert!(page.js.close_request());
    assert_eq!(page.run("$('d').open"), "false");
    page.run("$('d').closedBy = 'none'; $('d').showModal()");
    assert!(!page.js.close_request());
    assert_eq!(page.run("$('d').open"), "true");
}

#[test]
fn hostile_popovers() {
    let mut page = Page::new("<div popover id=a>x</div><div popover id=b>y</div><dialog id=d>");
    // They open each other for ever.
    page.run("$('a').addEventListener('beforetoggle', (e) => { if (e.newState === 'closed') try { $('b').showPopover(); } catch (e) {} }); $('b').addEventListener('beforetoggle', (e) => { if (e.newState === 'closed') try { $('a').showPopover(); } catch (e) {} }); $('a').showPopover();");
    page.js.light_dismiss(None);
    page.js.close_request();
    page.turn();
    page.host.errors.borrow_mut().clear();
    // Gone in the middle of it.
    page.run("$('d').addEventListener('beforetoggle', () => $('d').remove()); $('d').showModal()");
    assert!(page
        .js
        .top_layer()
        .iter()
        .all(|t| t.1 == TopLayerKind::AutoPopover));
}

#[test]
fn forms_of_custom_elements() {
    let mut page = Page::new(
        "<form><my-field id=f name=n></my-field><x-other id=o></x-other><input id=i></form>",
    );
    let (f, o, i) = (page.id("f"), page.id("o"), page.id("i"));
    assert_eq!(page.js.form_state(f), None);
    page.run(
        "customElements.define('my-field', class extends HTMLElement { static formAssociated = true; constructor() { super(); this.x = this.attachInternals(); } });
         customElements.define('x-other', class extends HTMLElement { constructor() { super(); this.x = this.attachInternals(); } });",
    );
    assert_eq!((page.js.form_state(o), page.js.form_state(i)), (None, None));
    let state = page.js.form_state(f).unwrap();
    assert!(state.valid && state.entries.is_empty());
    page.run(
        "$('f').x.setFormValue('text'); $('f').x.setValidity({ valueMissing: true }, 'please')",
    );
    let state = page.js.form_state(f).unwrap();
    assert_eq!((state.valid, state.message.as_str()), (false, "please"));
    let text = |name: Option<&str>, text: &str| FormEntry {
        name: name.map(str::to_owned),
        value: FormValue::Text(text.to_owned()),
    };
    assert_eq!(state.entries, [text(None, "text")]);
    page.run("const d = new FormData(); d.append('a', '1'); d.append('b', new File(['xyz'], 'f.txt', { type: 'text/plain' })); $('f').x.setFormValue(d); $('f').x.setValidity({})");
    let state = page.js.form_state(f).unwrap();
    assert!(state.valid);
    let file = FormEntry {
        name: Some("b".to_owned()),
        value: FormValue::File {
            name: "f.txt".to_owned(),
            mime: "text/plain".to_owned(),
            bytes: b"xyz".to_vec(),
        },
    };
    assert_eq!(state.entries, [text(Some("a"), "1"), file]);
}

/// Who hears `command`, and of what.
#[test]
fn commands_are_told_to_who_knows_them() {
    let mut page = Page::new("<button id=b>x</button><div id=v></div><div id=p popover></div><dialog id=d></dialog><svg id=s></svg>");
    page.run("for (const id of ['v', 'p', 'd', 's']) hear(id, 'command', (e) => `${id}:${e.command}`);
        const press = (id, command) => { $('b').commandForElement = $(id); $('b').command = command; $('b').click(); }; 0");
    page.run("for (const id of ['v', 's', 'p']) for (const c of ['close', 'show-popover', '--own', 'other']) press(id, c); 0");
    assert_eq!(page.log(), "v:show-popover v:--own s:--own p:close p:show-popover p:--own");
    assert_eq!(page.run("$('p').matches(':popover-open')"), "true");
    // The method of the page is not asked, and nothing is thrown.
    assert_eq!(page.run("$('d').showModal = () => log.push('page'); press('d', 'show-modal'); press('d', 'show-modal'); $('d').open"), "true");
    assert_eq!(page.run("$('d').addEventListener('command', () => $('d').remove(), { once: true }); press('d', 'close'); $('d') === null"), "true");
    assert_eq!(page.log(), "d:show-modal d:show-modal d:close");
}

#[test]
fn hints_replace_hints_above_an_auto_menu() {
    let mut page = Page::new("<div popover id=m></div><div popover=hint id=a></div><div popover=hint id=b></div>");
    page.run("$('m').showPopover(); $('a').showPopover(); $('b').showPopover()");
    assert_eq!(page.run("['m','a','b'].map(id => $(id).matches(':popover-open')).join()"), "true,false,true");
    assert!(page.js.close_request());
    assert_eq!(page.run("$('m').matches(':popover-open') && !$('b').matches(':popover-open')"), "true");
}

#[test]
fn listener_options_are_read_once_even_for_null_callbacks() {
    let mut p = Page::new("");
    assert_eq!(
        p.run(r#"
            const opts = {
                get capture() { log.push("capture"); return true; },
                get once() { log.push("once"); return false; },
                get passive() { log.push("passive"); return true; },
                get signal() { log.push("signal"); return undefined; }
            };
            document.addEventListener("probe", null, opts);
            document.removeEventListener("probe", null, opts);
            log.join(" ")
        "#),
        "capture once passive signal capture"
    );
}
