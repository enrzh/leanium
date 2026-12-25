//! Style sheets as objects: rules, their lists, and what script may put in.
#[macro_use]
mod common;
use common::*;

fn sheet(css: &str) -> lean_js::JsRuntime {
    let (mut js, _) = page(&format!("<style id=st>{css}</style>"));
    run(&mut js, "s = st.sheet; tryIt = (f) => { try { return `${f()}` } catch (e) { return e.name } }; 1");
    js
}

#[test]
fn lists_live_on() {
    let mut js = sheet("a { color: red } b { top: 0 } @media print { i { left: 0 } }");
    check(
        &mut js,
        &[
            ("l = s.cssRules; [a, b, m] = l; s.deleteRule(0); [l === s.cssRules, l.length, l[0] === b, l[1] === m].join()", "true,2,true,true"),
            ("[a.parentStyleSheet, a.cssText, b.parentStyleSheet === s].join('|')", "|a { color: red; }|true"),
            // A rule that is gone does not reach the page.
            ("a.style.color = 'blue'; st.textContent.includes('blue')", "false"),
            ("b.style.top = '5px'; [st.textContent.includes('5px'), s.cssRules[0] === b].join()", "true,true"),
            ("b.selectorText = 'p:nope'; b.selectorText = ' p>q '; b.selectorText", "p > q"),
            ("m.insertRule('u { right: 0 }', 1); [m.cssRules.length, m.cssRules[1].parentRule === m, st.textContent.includes('u {')].join()", "2,true,true"),
            ("x = m.cssRules[0]; m.deleteRule(0); [x.parentRule, m.cssRules.length, m.cssText].join('|')", "|1|@media print {\n  u { right: 0; }\n}"),
            ("m.media.mediaText = 'screen, (min-width:  1px)'; m.conditionText", "screen, (min-width: 1px)"),
            ("st.textContent = 'z {}'; [s === st.sheet || st.sheet.cssRules.length === 1, st.sheet.cssRules[0].selectorText].join()", "true,z"),
        ],
    );
}

#[test]
fn what_cannot_be_inserted() {
    let mut js = sheet("@import 'x.css'; @layer a, b; a {}");
    check(
        &mut js,
        &[
            ("['', 'a', 'a:nope {}', 'a, , b {}', '> a {}', '@nope {}', '@media', 'a {} b {}', '@layer 1 {}', '@scope (:nope) {}', '@keyframes {}', '{}']\
              .map((t) => tryIt(() => s.insertRule(t))).join()", &["SyntaxError"; 12].join(",")),
            ("tryIt(() => s.insertRule('b {}', 9))", "IndexSizeError"),
            ("tryIt(() => s.insertRule('b {}', -1))", "IndexSizeError"),
            ("tryIt(() => s.deleteRule(3))", "IndexSizeError"),
            ("tryIt(() => s.insertRule('b {}', 0))", "HierarchyRequestError"),
            ("tryIt(() => s.insertRule('@import \"y\";', 3))", "HierarchyRequestError"),
            ("tryIt(() => s.insertRule('@namespace \"y\";', 1))", "InvalidStateError"),
            ("s.cssRules.length", "3"),
            ("s.insertRule('b{top:0', 3)", "3"),
            ("s.insertRule('c{top:1px}', 4); s.cssRules[3].cssText + s.cssRules[4].cssText", "b { top: 0; }c { top: 1px; }"),
            ("[s.cssRules[0].href, s.cssRules[1].nameList].join('|')", "x.css|a,b"),
        ],
    );
}

#[test]
fn rules_of_all_kinds() {
    let mut js = sheet(
        "@scope (.a) to (> .b) { p { top: 0 } } @scope { q {} } @layer x.y { }
         @supports (top: 0) { p { } } @container box (width > 1px) { p { } }
         @keyframes k { from { top: 0 } 50%, to { top: 1px } }
         @font-face { font-family: F; src: url(f) } @property --x { syntax: '<length>'; inherits: false; initial-value: 1px }
         @namespace svg url(http://s); @counter-style c { system: fixed; symbols: a } @starting-style { p { top: 0 } }
         .p { top: 0; & .c { left: 0 } color: red; @media print { left: 1px } }",
    );
    check(
        &mut js,
        &[
            ("[...s.cssRules].map((r) => r.constructor.name.slice(3)).join()", "ScopeRule,ScopeRule,LayerBlockRule,SupportsRule,ContainerRule,KeyframesRule,FontFaceRule,PropertyRule,NamespaceRule,CounterStyleRule,StartingStyleRule,StyleRule"),
            ("r = s.cssRules; r[0].cssText", "@scope (.a) to (> .b) {\n  p { top: 0; }\n}"),
            ("[r[0].start, r[0].end, r[1].start, r[1].cssText].join('|')", ".a|> .b||@scope {\n  q { }\n}"),
            ("[r[2].name, r[3].conditionText, r[4].containerName, r[4].containerQuery].join('|')", "x.y|(top: 0)|box|(width > 1px)"),
            ("[r[5].name, r[5].length, r[5].findRule('to,50%'), r[5].findRule('50%, to').keyText, r[5][0]].join('|')", "k|2||50%, 100%|"),
            ("r[5].appendRule('10% { left: 0 }'); r[5].deleteRule('from'); [...r[5].cssRules].map((k) => k.keyText).join('|')", "50%, 100%|10%"),
            ("[r[7].name, r[7].syntax, r[7].inherits, r[7].initialValue, r[8].prefix, r[8].namespaceURI].join('|')", "--x|<length>|false|1px|svg|http://s"),
            // What has no interface here is not lost when others change.
            ("s.deleteRule(0); st.textContent.includes('@counter-style c { system: fixed; symbols: a }')", "true"),
            ("n = r[r.length - 1]; [...n.cssRules].map((c) => c.constructor.name).join()", "CSSStyleRule,CSSNestedDeclarations,CSSMediaRule"),
            ("n.cssRules[2].cssRules[0].style.left + n.style.length", "1px1"),
            ("n.insertRule('+ b { top: 0 }'); n.insertRule('right: 0', 1); n.cssText", ".p {\n  top: 0;\n  + b { top: 0; }\n  right: 0;\n  & .c { left: 0; }\n  color: red;\n  @media print {\n  left: 1px;\n}\n}"),
        ],
    );
}

/// Text made to take long, or to nest without end.
#[test]
fn hostile_sheets() {
    let mut js = sheet("");
    check(
        &mut js,
        &[
            ("s.insertRule('a{'.repeat(3000)); s.cssRules.length", "1"),
            ("s.insertRule('a{}'); s.deleteRule(0); s.cssRules.length", "1"),
            ("tryIt(() => s.insertRule(':not('.repeat(100000) + '{}'))", "SyntaxError"),
            // A list that is read while it changes.
            ("for (let i = 0; i < 300; i++) s.insertRule(`.c${i} { top: ${i}px }`, s.cssRules.length); let n = 0; for (const r of s.cssRules) { if (n++ < 100) s.deleteRule(s.cssRules.length - 1) } s.cssRules.length + ',' + n", "201,201"),
        ],
    );
    let t = std::time::Instant::now();
    assert_eq!(run(&mut js, "for (let i = 0; i < 3000; i++) s.insertRule(`.d${i} { top: ${i}px }`, s.cssRules.length); s.cssRules.length"), "3201");
    assert!(t.elapsed().as_secs() < 20, "{:?}", t.elapsed());
}

#[test]
fn supports() {
    let (mut js, _) = page("");
    check(
        &mut js,
        &[
            ("['(color: red)', 'color: red', '(nope: 1)', 'not (nope: 1)', '(color: red) and (nope: 1)', '(color: red) or (nope: 1)', '((color: red))',\
              '(color: red) and (top: 0) or (left: 0)', 'selector(a > b)', 'selector(:nope)', 'not selector(:nope)', '', '(', 'x(y)', '(--a: b)']\
              .map((c) => +CSS.supports(c)).join('')", "110101101010001"),
            ("CSS.supports('('.repeat(100000) + 'color: red' + ')'.repeat(100000))", "false"),
            ("[CSS.supports('color', 'red'), CSS.supports('nope', 'red')].join()", "true,false"),
        ],
    );
}

/// The other half of a lone baseline is `start`, which is not left out.
#[test]
fn place_content_with_a_baseline() {
    let (mut js, _) = page("<p id=b>");
    check(
        &mut js,
        &[
            ("said = (v) => { b.style.cssText = ''; b.style.placeContent = v; return b.style.placeContent }; said('baseline')", "baseline start"),
            ("[said('baseline start'), said('last baseline'), said('last baseline end')].join()", "baseline start,last baseline start,last baseline end"),
            ("[said('center'), said('start start'), said('start end')].join()", "center,start,start end"),
            ("b.style.cssText = 'place-items: baseline'; b.style.placeItems", "baseline"),
        ],
    );
}

#[test]
fn registered_properties() {
    struct Registry(std::rc::Rc<std::cell::RefCell<Vec<String>>>);
    impl lean_js::JsHost for Registry {
        no_trusted_types!();
        fn log(&mut self, _: lean_js::LogLevel, _: &str) {}
        fn register_property(&mut self, name: &str, syntax: &str, inherits: bool, initial: Option<&str>) -> bool {
            self.0.borrow_mut().push(format!("{name} {syntax} {inherits} {initial:?}"));
            syntax != "<x>"
        }
    }
    let seen = std::rc::Rc::default();
    let doc = lean_dom::parse_html(b"<body>", None);
    let host = Box::new(Registry(std::rc::Rc::clone(&seen)));
    let mut js = lean_js::JsRuntime::new(lean_js::JsConfig::default(), host, doc, "https://example.com/").unwrap();
    check(
        &mut js,
        &[
            ("set = (d) => { try { return `${CSS.registerProperty(d)}` } catch (e) { return e.name } }; set({ name: '--a', syntax: '<length>', inherits: false, initialValue: '1px' })", "undefined"),
            ("[set({ name: '--a', inherits: true }), set({ name: '--b', syntax: '<x>', inherits: true }), set({ name: '--b', inherits: true })].join()", "InvalidModificationError,SyntaxError,undefined"),
            ("[set(), set({ name: '--c' }), set({ inherits: true }), set({ name: 'c', inherits: true }), set({ name: '--', inherits: true })].join()", "TypeError,TypeError,TypeError,SyntaxError,SyntaxError"),
        ],
    );
    let expected = ["--a <length> false Some(\"1px\")", "--b <x> true None", "--b * true None"];
    assert_eq!(*seen.borrow(), expected);
}
