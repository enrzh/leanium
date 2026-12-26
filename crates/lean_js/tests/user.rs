//! What the user does and what only the user may ask for: states of elements,
//! validity, the full screen, `inert`.

#[macro_use]
mod common;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use common::{check, run};
use lean_dom::NodeId;
use lean_js::{DomView, JsConfig, JsError, JsHost, JsRuntime, LogLevel, UserState};

#[derive(Default)]
struct Seen {
    asked: Vec<Option<NodeId>>,
    states: Vec<(NodeId, UserState)>,
    refuses: bool,
    opened: usize,
}

struct Host(Rc<RefCell<Seen>>);

impl JsHost for Host {
    no_trusted_types!();
    fn user_state(&mut self, node: NodeId) -> UserState {
        let seen = self.0.borrow();
        let state = seen.states.iter().find(|(n, _)| *n == node);
        state.map(|(_, s)| *s).unwrap_or_default()
    }
    fn allows_fullscreen(&mut self) -> bool {
        !self.0.borrow().refuses
    }
    fn request_fullscreen(&mut self, _: &DomView, element: Option<NodeId>) -> bool {
        self.0.borrow_mut().asked.push(element);
        true
    }
    fn open_window(&mut self, _: &str, _: &str, _: &str) -> bool {
        self.0.borrow_mut().opened += 1;
        true
    }
    fn uncaught(&mut self, error: &JsError) {
        panic!("{error:?}");
    }
    fn log(&mut self, _: LogLevel, message: &str) {
        println!("{message}");
    }
}

fn page(html: &str) -> (JsRuntime, Rc<RefCell<Seen>>) {
    let seen = Rc::new(RefCell::new(Seen::default()));
    let doc = lean_dom::parse_html(html.as_bytes(), None);
    let host = Box::new(Host(seen.clone()));
    let js = JsRuntime::new(JsConfig::default(), host, doc, "https://a.test/").unwrap();
    (js, seen)
}

fn node(js: &JsRuntime, id: &str) -> NodeId {
    js.with_document(|d| d.descendants(d.root()).find(|&n| d.attr(n, lean_dom::atoms::ID) == Some(id))).unwrap()
}

#[test]
fn selectors_ask_the_host_what_the_user_does() {
    let (mut js, seen) = page("<div id=a><input id=b><input id=c></div>");
    let (a, b, c) = (node(&js, "a"), node(&js, "b"), node(&js, "c"));
    seen.borrow_mut().states = vec![
        (a, UserState { hover: true, active: true, target: true, fullscreen: true, ..Default::default() }),
        (b, UserState { hover: true, focus_visible: true, user_valid: true, ..Default::default() }),
        (c, UserState { user_invalid: true, ..Default::default() }),
    ];
    let mut ids = |selector: &str, wanted: &str| {
        let code = format!("[...document.querySelectorAll('{selector}')].map((e) => e.id).join()");
        check(&mut js, &[(&code, wanted)]);
    };
    ids(":hover", "a,b");
    ids(":active", "a");
    ids(":target", "a");
    ids(":fullscreen", "a");
    ids(":focus-visible", "b");
    ids(":user-valid", "b");
    ids(":user-invalid", "c");
    ids("#a:target > :not(:user-valid)", "c");
    // And again when it has changed.
    seen.borrow_mut().states.clear();
    let mut ids = |selector: &str| check(&mut js, &[(&format!("document.querySelectorAll('{selector}').length"), "0")]);
    ids(":hover");
    ids(":user-invalid");
}

#[test]
fn controls_know_whether_they_are_right() {
    let (mut js, _) = page(
        "<form id=f><input id=a required><input id=b type=number min=2 max=9 step=2 value=5>\
         <input id=c type=email value=x><input id=d pattern='a+' value=aab><input id=e required disabled>\
         <select id=g required><option value=''>-<option value=1>1</select><textarea id=h required></textarea>\
         <input id=i type=radio name=r required><input id=j type=radio name=r><button id=k>x</button></form><p id=p>",
    );
    let valid = |js: &mut JsRuntime, id: &str| {
        let n = node(js, id);
        js.is_valid(n)
    };
    for id in ["a", "b", "c", "d", "g", "h", "i", "j"] {
        assert_eq!(valid(&mut js, id), Some(false), "{id}");
    }
    assert_eq!(valid(&mut js, "k"), Some(true));
    assert_eq!((valid(&mut js, "e"), valid(&mut js, "p")), (None, None));
    check(
        &mut js,
        &[
            ("a.validity.valueMissing + ',' + b.validity.stepMismatch + ',' + c.validity.typeMismatch + ',' + d.validity.patternMismatch", "true,true,true,true"),
            ("a.validity === a.validity && a.validity instanceof ValidityState", "true"),
            ("let bad = []; f.addEventListener('invalid', (e) => bad.push(e.target.id), true); f.checkValidity() + bad.join()", "falsea,b,c,d,g,h,i,j"),
            ("a.value = 'x'; b.value = 4; c.value = 'x@y.z'; d.value = 'aa'; g.value = '1'; h.value = 'x'; j.checked = true; f.checkValidity()", "true"),
            ("b.value = 1; b.validity.rangeUnderflow + ',' + b.validity.valid", "true,false"),
            ("b.value = 2; a.setCustomValidity('no'); a.validationMessage + a.validity.customError + a.checkValidity()", "notruefalse"),
            ("a.setCustomValidity(''); a.checkValidity()", "true"),
            ("let sent = 0; f.onsubmit = (e) => { sent++; e.preventDefault(); }; b.value = 3; f.requestSubmit(); f.noValidate = true; f.requestSubmit(); sent", "1"),
        ],
    );
    assert_eq!(valid(&mut js, "a"), Some(true));
}

#[test]
fn inputs_keep_their_step_base_and_sanitized_value() {
    let (mut js, _) = page("<input id=n type=number value=0.25><input id=m type=month value=2024-02 step=2>");
    check(
        &mut js,
        &[
            ("const state = n.validity; state.stepMismatch + ',' + m.validity.stepMismatch", "false,false"),
            ("n.value = 1; state.stepMismatch", "true"),
            ("const k = document.createElement('input'); k.type = 'color'; k.value = 'crimson'; k.value", "#dc143c"),
            ("k.alpha = true; k.colorSpace = 'display-p3'; k.value = 'color(display-p3 3 none .2 / .6)'; k.value", "color(display-p3 3 0 0.2 / 0.6)"),
            ("n.value = ''; n.min = 7; n.stepDown(); n.value", "7"),
            ("n.type = 'text'; n.value = 'oops'; n.type = 'number'; n.type = 'text'; n.value", ""),
            ("m.valueAsDate = new Date(Date.UTC(1969, 11)); m.value + ',' + m.valueAsNumber", "1969-12,-1"),
            ("m.setCustomValidity('bad'); m.oninvalid = e => e.preventDefault(); m.reportValidity() + m.validationMessage", "falsebad"),
        ],
    );
}

#[test]
fn controls_clean_their_values_and_have_a_selection() {
    let (mut js, _) = page("<input id=a><input id=n type=number><input id=r type=range><input id=d type=date><input id=c type=checkbox>");
    check(
        &mut js,
        &[
            ("a.value = 'a\\nb'; a.value + a.selectionStart + a.selectionEnd", "ab22"),
            ("a.setSelectionRange(0, 1); a.setRangeText('xy'); a.value + a.selectionStart + a.selectionEnd", "xyb02"),
            ("a.select(); a.selectionStart + ',' + a.selectionEnd", "0,3"),
            ("n.value = 'x'; n.value + '|' + n.valueAsNumber + '|' + n.selectionStart", "|NaN|null"),
            ("n.valueAsNumber = 3; n.stepUp(2); n.value", "5"),
            ("r.value + ',' + (r.value = 500, r.value)", "50,100"),
            ("d.value = '2024-02-28'; d.stepUp(); d.value + ' ' + d.valueAsDate.getTime()", "2024-02-29 1709164800000"),
            ("c.indeterminate = true; c.click(); c.indeterminate + ',' + c.checked", "false,true"),
        ],
    );
}

#[test]
fn textarea_defaults_and_selection_follow_the_current_value() {
    let (mut js, _) = page("<form id=f><textarea id=x>abc</textarea></form>");
    check(
        &mut js,
        &[
            ("x.value = 'abc'; x.defaultValue = 'new'; x.value + ':' + x.textContent", "abc:new"),
            ("x.setSelectionRange(1, 2, 'backward'); x.value = 'abc'; x.selectionDirection", "backward"),
            ("const pos = () => x.selectionStart + ',' + x.selectionEnd; x.setRangeText('XY', 1, 2, 'select'); pos()", "1,3"),
            ("x.setRangeText('Q', 0, 1, 'end'); pos()", "1,1"),
            ("x.setRangeText('Y', 2, 3, 'start'); pos()", "2,2"),
            ("x.setRangeText('abc', 0, 1, 'preserve'); pos()", "4,4"),
            ("f.reset(); x.value + ':' + pos()", "new:0,0"),
        ],
    );
}

#[test]
fn the_full_screen_takes_a_click() {
    let (mut js, seen) = page("<div id=a><p id=b></p></div>");
    let a = node(&js, "a");
    check(
        &mut js,
        &[
            ("log = []; for (const t of ['fullscreenchange', 'fullscreenerror']) document.addEventListener(t, (e) => log.push(t + (e.target.id ?? 'document'))); document.fullscreenEnabled", "true"),
            ("a.requestFullscreen().then(() => log.push('in'), (e) => log.push(e.name)); 0", "0"),
        ],
    );
    js.run_until_idle(Duration::from_secs(1));
    check(&mut js, &[("log.splice(0).join()", "TypeError,fullscreenerrora")]);
    assert!(seen.borrow().asked.is_empty());

    js.user_activated();
    check(&mut js, &[("a.requestFullscreen().then(() => log.push('in'), (e) => log.push(e.name)); document.fullscreenElement === null && !navigator.userActivation.isActive && navigator.userActivation.hasBeenActive", "true")]);
    assert_eq!(seen.borrow().asked, [Some(a)]);
    js.fullscreen_changed(Some(a));
    check(&mut js, &[("log.splice(0).join() + document.fullscreenElement.id + document.querySelector(':fullscreen').id", "fullscreenchangea,inaa")]);
    // The activation has been used.
    check(&mut js, &[("b.requestFullscreen().catch(() => {}); 0", "0")]);
    assert_eq!(seen.borrow().asked.len(), 1);

    check(&mut js, &[("document.exitFullscreen().then(() => log.push('out')); 0", "0")]);
    assert_eq!(seen.borrow().asked.last(), Some(&None));
    js.fullscreen_changed(None);
    js.run_until_idle(Duration::from_secs(1));
    check(&mut js, &[("log.filter((x) => !x.includes('error')).join() + document.fullscreenElement", "fullscreenchangea,outnull")]);

    seen.borrow_mut().refuses = true;
    js.user_activated();
    check(&mut js, &[("document.fullscreenEnabled", "false"), ("a.requestFullscreen().catch(() => {}); 0", "0")]);
    assert_eq!(seen.borrow().asked.len(), 2);
}

#[test]
fn a_window_uses_up_the_click() {
    let (mut js, seen) = page("");
    js.user_activated();
    assert!(js.is_user_activated());
    check(&mut js, &[("window.open('https://b.test/'); navigator.userActivation.isActive", "false")]);
    assert_eq!(seen.borrow().opened, 1);
    assert!(!js.use_activation());
    js.user_activated();
    assert!(js.use_activation() && !js.use_activation());
}

#[test]
fn reports_lead_to_the_first_control_that_is_wrong() {
    let (mut js, _) = page("<form id=f><input id=a><input id=b required><input id=c required><button id=d>x</button></form>");
    check(
        &mut js,
        &[
            ("d.focus(); const heard = []; for (const e of [a, b, c]) e.oninvalid = () => heard.push(e.id); [f.reportValidity(), document.activeElement.id, heard].join()", "false,b,b,c"),
            ("d.focus(); [f.checkValidity(), c.checkValidity(), document.activeElement.id].join()", "false,false,d"),
            ("b.oninvalid = () => false; [f.reportValidity(), document.activeElement.id].join()", "false,c"),
            ("a.focus(); [a.reportValidity(), c.reportValidity(), document.activeElement.id].join()", "true,false,c"),
            ("b.value = c.value = 1; d.focus(); [f.reportValidity(), document.activeElement.id].join()", "true,d"),
        ],
    );
}

#[test]
fn what_is_inert_gets_no_focus() {
    let (mut js, _) = page("<div id=o inert><button id=a>a</button></div><button id=b>b</button><dialog id=d><button id=c>c</button></dialog>");
    check(
        &mut js,
        &[
            ("a.focus(); document.activeElement === document.body", "true"),
            ("o.inert = false; a.focus(); document.activeElement.id", "a"),
            // All but the dialog is inert while it is modal.
            ("d.showModal(); b.focus(); document.activeElement.id", "c"),
            ("d.close(); b.focus(); document.activeElement.id", "b"),
        ],
    );
}

/// A listener that clicks something else gets no further than once around.
#[test]
fn a_click_within_a_click() {
    let (mut js, _) = page("<body><p id=p><b id=b></b></p>");
    run(&mut js, "n = 0; p.onclick = () => { n++; b.click() }; b.click(); m = n; b.click()");
    check(&mut js, &[("m", "1"), ("n", "2")]);
}

#[test]
fn handlers_for_the_full_screen() {
    let (mut js, _) = page("<body><p id=p onfullscreenchange='said = event.type'></p>");
    run(&mut js, "said = ''; p.dispatchEvent(new Event('fullscreenchange'))");
    check(&mut js, &[
        ("said", "fullscreenchange"),
        ("['onfullscreenchange', 'onfullscreenerror'].map((n) => [Element, Document].every((c) => n in c.prototype) && !(n in window)).join()", "true,true"),
    ]);
}

/// Two elements fill the screen, one after the other: leaving takes one away.
#[test]
fn leaving_the_full_screen_for_the_one_below() {
    let (mut js, _) = page("<div id=a><p id=b></p></div>");
    let (a, b) = (node(&js, "a"), node(&js, "b"));
    for (id, now) in [("a", a), ("b", b)] {
        js.user_activated();
        run(&mut js, &format!("{id}.requestFullscreen()"));
        js.fullscreen_changed(Some(now));
    }
    run(&mut js, "log = ''; document.exitFullscreen().then(() => log += 'out', () => log += 'refused')");
    js.fullscreen_changed(Some(a));
    js.run_until_idle(Duration::from_secs(1));
    check(&mut js, &[("log + document.fullscreenElement.id", "outa")]);
}

#[test]
fn a_change_of_the_type_leads_the_value_along() {
    let (mut js, _) = page("<input id=a value=markup><input id=b><input id=c value=markup>");
    let both = "a.value + ',' + a.getAttribute('value')";
    // The type before, what is put in, the type then, and the value and the attribute there.
    let cases = [
        ("text", "typed", "hidden", "typed,typed"),
        ("text", "typed", "submit", "typed,typed"),
        ("password", "typed", "checkbox", "typed,typed"),
        ("text", "", "hidden", "markup,markup"),
        ("text", "typed", "password", "typed,markup"),
        ("text", "typed", "file", ",markup"),
        ("hidden", "other", "text", "other,other"),
        ("radio", "other", "text", "other,other"),
        ("hidden", "other", "checkbox", "other,other"),
        ("hidden", "other", "file", ",other"),
    ];
    for (before, value, now, then) in cases {
        for change in [format!("a.type = '{now}'"), format!("a.setAttribute('TYPE', '{now}')"), format!("a.getAttributeNode('type').value = '{now}'")] {
            let js_text = format!("a.type = 'text'; a.type = '{before}'; a.setAttribute('value', 'markup'); a.value = '{value}'; {change}; {both}");
            check(&mut js, &[(js_text.as_str(), then)]);
        }
    }
    check(
        &mut js,
        &[
            // From now on the attribute counts, and nothing that was typed comes back.
            ("b.value = 'typed'; b.type = 'hidden'; b.setAttribute('value', 'new'); b.value", "new"),
            ("b.type = 'text'; b.value + b.defaultValue", "newnew"),
            ("b.setAttribute('value', 'newer'); b.value", "newer"),
            ("b.value = 'typed'; b.type = 'file'; b.type = 'text'; b.value", "newer"),
            // Without a type it is one for text.
            ("b.type = 'hidden'; b.value = 'x'; b.removeAttribute('type'); b.setAttribute('value', 'y'); b.value", "y"),
            ("b.type = 'checkbox'; b.removeAttribute('value'); b.value", "on"),
            ("b.type = 'text'; b.value", ""),
            // The attribute is told of like any other, but only if it changes.
            ("var seen = ''; var o = new MutationObserver(() => {}); o.observe(c, { attributes: true }); c.value = 'typed'; c.type = 'hidden'; o.takeRecords().map((r) => r.attributeName).join()", "type,value"),
            ("c.type = 'text'; o.takeRecords().map((r) => r.attributeName).join()", "type"),
        ],
    );
}

#[test]
fn what_is_in_an_input_is_no_attribute() {
    let (mut js, _) = page(
        "<form id=f><input id=a value=markup placeholder=x><input id=p type=password placeholder=x><input id=h type=hidden value=1></form>",
    );
    check(
        &mut js,
        &[
            ("var told = 0; new MutationObserver((all) => told += all.length).observe(f, { attributes: true, subtree: true }); a.value = 'typed'; p.value = 'made up'; a.value + p.value", "typedmade up"),
            ("a.getAttribute('value') + p.getAttribute('value') + p.hasAttribute('value')", "markupnullfalse"),
            ("f.innerHTML.includes('typed') || p.outerHTML.includes('made')", "false"),
            ("document.querySelectorAll('[value^=ty], [value*=made]').length + ',' + document.querySelectorAll('[value=markup]').length", "0,1"),
            ("a.defaultValue + ',' + p.defaultValue", "markup,"),
            ("document.querySelectorAll(':placeholder-shown').length", "0"),
            ("told", "0"),
            ("var c = f.cloneNode(true).children; c[0].value + c[1].value + c[0].getAttribute('value') + c[0].defaultValue", "typedmade upmarkupmarkup"),
            // Another default is no other value, until there is a reset.
            ("a.setAttribute('value', 'new'); a.value + a.defaultValue", "typednew"),
            ("new FormData(f), f.reset(); [a.value, p.value, h.value].join()", "new,,1"),
            ("document.querySelectorAll(':placeholder-shown').length", "1"),
            ("a.setAttribute('value', 'more'); a.value", "more"),
            // These have nothing but the attribute.
            ("h.value = '2'; h.getAttribute('value') + h.outerHTML.includes('2')", "2true"),
            ("p.value = 'x'; p.type = 'text'; p.value + p.getAttribute('value')", "xnull"),
            ("var n = document.createElement('input'); n.type = 'number'; n.setAttribute('value', '3'); n.stepUp(); n.value + n.getAttribute('value')", "43"),
        ],
    );
}

/// Libraries put a `value` of their own on an element to see what script writes there.
#[test]
fn methods_of_controls_do_not_go_through_what_the_page_put_on_them() {
    let (mut js, _) = page("<input id=t value=abc><input id=n type=number value=1><input id=c type=checkbox><textarea id=a>abc</textarea>");
    run(
        &mut js,
        "var wrote = 0; for (const [e, key] of [[t, 'value'], [n, 'value'], [a, 'value'], [c, 'checked']]) {
            const d = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(e), key);
            Object.defineProperty(e, key, { configurable: true, get() { return d.get.call(this) }, set(v) { wrote++; d.set.call(this, v) } });
        }",
    );
    check(
        &mut js,
        &[
            ("t.setRangeText('X', 0, 1); a.setRangeText('Y', 0, 1); n.stepUp(); n.stepDown(3); [t.value, a.value, n.value, wrote].join()", "Xbc,Ybc,-1,0"),
            ("n.valueAsNumber = 5; c.click(); [n.value, c.checked, wrote].join()", "5,true,0"),
            ("t.value = 'x'; wrote", "1"),
        ],
    );
}

#[test]
fn steps_are_counted_in_decimals() {
    let (mut js, _) = page("<input id=n type=number><input id=d type=date>");
    let wrong = |step: &str, value: &str| format!("n.step = '{step}'; n.value = '{value}'; n.validity.stepMismatch");
    let cases = [
        ("0.01", "123456789.01", "false"),
        ("0.01", "123456789.015", "true"),
        ("0.003", "3.6", "false"),
        ("1e-12", "-12345678.9", "false"),
        ("3e-15", "17", "true"),
        ("1e-300", "1e300", "false"),
        ("", "-.8", "true"),
    ];
    for (step, value, want) in cases {
        check(&mut js, &[(wrong(step, value).as_str(), want)]);
    }
    check(
        &mut js,
        &[
            ("d.value = '2024-01-02'; d.valueAsDate = undefined; d.value", ""),
            ("d.value = '0001-01-01'; d.stepDown(); d.value", "0001-01-01"),
            ("try { d.valueAsDate = 1 } catch (e) { e.name }", "TypeError"),
        ],
    );
}

#[test]
fn what_is_typed_into_a_textarea_counts_in_selectors() {
    let (mut js, _) = page("<textarea id=a placeholder=p value=stray dir=auto></textarea>");
    check(
        &mut js,
        &[
            ("a.matches(':placeholder-shown')", "true"),
            ("a.value = 'x'; a.matches(':placeholder-shown')", "false"),
            ("a.value = '\\u05d0'; a.matches(':dir(rtl)')", "true"),
            ("a.value = ''; a.defaultValue = '\\u05d0'; [a.matches(':placeholder-shown'), a.matches(':dir(rtl)')].join()", "true,false"),
            ("try { a.value = Symbol() } catch (e) { e.name }", "TypeError"),
        ],
    );
}

/// The prelude follows some attributes itself, which is nothing for the page to hear of.
#[test]
fn a_customized_control_hears_of_an_attribute_once() {
    let (mut js, _) = page("<p>");
    run(
        &mut js,
        "var heard = []; const told = (c) => class extends c {
            static observedAttributes = ['type', 'min', 'popovertarget'];
            attributeChangedCallback(...all) { heard.push(all.slice(0, 3).join(':')) } };
        customElements.define('x-i', told(HTMLInputElement), { extends: 'input' });
        customElements.define('x-b', told(HTMLButtonElement), { extends: 'button' });
        var i = document.createElement('input', { is: 'x-i' }); var b = document.createElement('button', { is: 'x-b' });",
    );
    check(
        &mut js,
        &[
            ("i.type = 'range'; i.value = 5; i.min = 10; heard.splice(0).join() + ' ' + i.value", "type::range,min::10 10"),
            ("b.setAttribute('popovertarget', 'x'); b.setAttribute('popovertarget', 'x'); heard.splice(0).join()", "popovertarget::x,popovertarget:x:x"),
        ],
    );
}

/// Script that presses a button is no press by the user.
#[test]
fn a_popover_that_script_opens_is_no_press() {
    let (mut js, _) = page("<button id=b popovertarget=p>x</button><p id=p popover>y</p>");
    check(&mut js, &[("b.click(); p.matches(':popover-open')", "true"), ("navigator.userActivation.isActive", "false")]);
    assert!(!js.is_user_activated());
}
