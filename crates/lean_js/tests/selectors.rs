//! `querySelector`, `matches`, `insertRule` and style sheets know the same
//! selectors.

mod common;
use common::*;

/// In all forms that the style engine knows, or not.
const SELECTORS: &str = "a:link a:any-link a:-webkit-any-link a:visited a:hover a:active a:focus a:focus-visible \
    a:focus-within a:target a:target-within a:checked a:indeterminate a:default a:disabled a:enabled a:required \
    a:optional a:valid a:invalid a:user-valid a:user-invalid a:in-range a:out-of-range a:read-only a:read-write \
    a:placeholder-shown a:autofill a:-webkit-autofill a:defined a:open a:heading a:has-slotted a:modal \
    a:popover-open a:fullscreen a:-webkit-full-screen a:playing a:paused a:picture-in-picture a:seeking a:buffering \
    a:stalled a:muted a:volume-locked a:local-link a:active-view-transition a:root a:scope a:empty \
    a:first-child a:last-child a:only-child a:first-of-type a:last-of-type a:only-of-type a:PAUSED \
    a:not(b) a:is(b,::before) a:where(b) a:has(>b) a:nth-child(2n+1) a:nth-last-child(odd) a:nth-of-type(2) \
    a:nth-last-of-type(2) a:lang(de,'en') a:dir(rtl) a:dir(up) a:heading(1,2) :host :host(a) :host-context(a) \
    a:state(x) a:active-view-transition-type(x) a::before a:before a::after a:after a::marker a::backdrop \
    a::first-letter a:first-letter a::first-line a:first-line a::placeholder a::selection a::file-selector-button \
    a::details-content a::cue a::grammar-error a::spelling-error a::target-text ::view-transition a::checkmark \
    a::picker-icon a::column a::scroll-marker a::scroll-marker-group a::search-text a::highlight(x) a::cue(b) \
    a::picker(select) ::view-transition-group(x) ::view-transition-image-pair(x) ::view-transition-old(x) \
    ::view-transition-new(x) ::view-transition-group-children(x) a::part(x) ::slotted(b) a::-webkit-x \
    a::before:hover *|a *|* |a [*|a] [|a] [a=b [a a:not(b \
    a:nope a:nope(b) a::nope a::nope(b) a:lang() a:dir() a:not() a:not(::before) a:has() a:heading(x) a::before.b \
    a::before#b x|a [x|a] a:nth-child(x) a:marker a:hover(b) a:lang a::part() a:: a: a:nth-of-type(1)x";

#[test]
fn all_know_the_same_selectors() {
    let (mut js, _) = page("<style></style><p>");
    js.eval(
        "const sheet = document.querySelector('style').sheet;
         const does = (f) => { try { f(); return 1; } catch (e) { if (e.name !== 'SyntaxError') throw e; return 0; } };
         const ask = (s) => [does(() => document.querySelector(s)), does(() => document.body.matches(s)),
           does(() => document.body.closest(s)), does(() => sheet.insertRule(`${s} {}`))].join('');",
        "test",
    )
    .unwrap();
    let more = ["a:nth-child(2 of b)", "a:nth-last-child(2n of b, c)", "a::part(x y)", "a::before b"];
    let mut wrong = Vec::new();
    for s in SELECTORS.split_ascii_whitespace().chain(more) {
        let style = u8::from(lean_style::supports_selector(s));
        let script = js.eval(&format!("ask({s:?})"), "test").unwrap().to_string();
        // An open bracket would take the rule with it.
        let open = s.starts_with("[a") && !s.ends_with(']') || s.ends_with("(b");
        let asked = if open { &script[..3] } else { &script[..] };
        if asked.bytes().any(|b| b != b'0' + style) {
            wrong.push(format!("{s}: style {style}, script {script}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn what_they_find() {
    let (mut js, _) = page(
        "<html lang=en><body><details open><summary>s</summary></details><h2 id=h>h</h2><p dir=rtl><b id=b>b</b></p>
         <p dir=auto id=auto>x</p><p lang=de-AT id=d></p><ul><li class=x><li><li class=x id=n><li class=x></ul>",
    );
    check(
        &mut js,
        &[
            ("const ids = (s) => [...document.querySelectorAll(s)].map((e) => e.id || e.localName).join(); ids(':open')", "details"),
            ("ids(':heading') + ids(':heading(2, 3)') + ids(':heading(1)')", "hh"),
            ("ids(':dir(rtl)')", "p,b"),
            ("auto.firstChild.data = '\\u05d0'; ids(':dir(rtl)')", "p,b,auto"),
            ("auto.firstChild.data = 'x'; ids(':dir(rtl)')", "p,b"),
            ("ids(':lang(de)') + ' ' + document.querySelectorAll(':lang(en)').length", "d 14"),
            ("ids('li:nth-child(2 of .x)') + ids('li:nth-last-child(2 of .x)')", "nn"),
            ("document.querySelector('li:not(.x)').className = 'x'; ids('li:nth-child(3 of .x)')", "n"),
            ("const host = document.body.appendChild(document.createElement('div')); host.append('t');
              const inner = host.attachShadow({ mode: 'open' }); inner.innerHTML = '<slot id=s></slot><slot name=y></slot>';
              const slotted = () => [...inner.querySelectorAll(':has-slotted')].map((e) => e.id).join(); slotted()", "s"),
            ("host.firstChild.remove(); slotted()", ""),
        ],
    );
}

/// Many siblings are counted once, not for each of them.
#[test]
fn counting_only_some_is_linear() {
    let (mut js, _) = page("");
    let source = "document.body.innerHTML = '<p class=x></p><p></p>'.repeat(20000);
        const start = Date.now(), counts = ['p:nth-child(2n of .x)', 'p:nth-last-child(5 of .x)'].map((s) => document.querySelectorAll(s).length);
        const time = Date.now() - start; [counts, time < 5000 || time].join()";
    assert_eq!(js.eval(source, "test").unwrap().to_string(), "10000,1,true");
}
