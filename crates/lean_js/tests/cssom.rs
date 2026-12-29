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
            ("const firstKey = r[5].findRule('10%'); r[5].appendRule('10% { left: 1px }'); r[5].deleteRule('10%'); r[5].findRule('10%') === firstKey", "true"),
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

/// `legacy` goes with `justify-items` only, so before it is a value of its own.
#[test]
fn place_items_with_legacy() {
    let mut js = checked("");
    check(
        &mut js,
        &[
            ("one('place-items', 'center legacy', 'align-items', 'justify-items')", "center legacy|center|legacy"),
            ("one('place-items', 'center center legacy', 'align-items', 'justify-items')", "center legacy center|center|legacy center"),
            ("one('place-items', 'start legacy left', 'align-items', 'justify-items')", "start legacy left|start|legacy left"),
            ("one('place-items', 'legacy center', 'align-items', 'justify-items')", "||"),
        ],
    );
}

/// The names of properties are put on their prototype whatever a page has done to all objects.
#[test]
fn styles_of_a_page_that_has_changed_all_objects() {
    let (mut js, _) = page("<p id=b>");
    check(
        &mut js,
        &[
            ("said = 0; Object.defineProperty(Object.prototype, 'first', { value: 1, configurable: true });
              Object.defineProperty(Object.prototype, 'last', { set() { said++ }, configurable: true });
              b.style.color = 'red'; [b.style.color, 'first' in CSSStyleProperties.prototype, Object.hasOwn(CSSStyleProperties.prototype, 'first'), said].join()", "red,true,false,0"),
        ],
    );
}

/// A page whose styles are checked by the engine, as in the browser.
fn checked(html: &str) -> lean_js::JsRuntime {
    struct Checks;
    impl lean_js::JsHost for Checks {
        no_trusted_types!();
        fn log(&mut self, _: lean_js::LogLevel, _: &str) {}
        fn css_value(&mut self, property: &str, value: &str) -> lean_js::CssValue {
            match lean_style::check_declaration(property, value) {
                lean_style::DeclarationCheck::Unchecked => lean_js::CssValue::Unchecked,
                lean_style::DeclarationCheck::Invalid => lean_js::CssValue::Invalid,
                lean_style::DeclarationCheck::Valid(v) => lean_js::CssValue::Valid(v),
            }
        }
    }
    let doc = lean_dom::parse_html(html.as_bytes(), None);
    let mut js = lean_js::JsRuntime::new(lean_js::JsConfig::default(), Box::new(Checks), doc, "https://example.com/").unwrap();
    // `text`: what is left of a block. `one`: a value as it is read again, also
    // from the attribute, and some of the longhands.
    run(
        &mut js,
        "d = document.createElement('p'); s = d.style;
         text = (css) => { s.cssText = css; const t = s.cssText; s.cssText = t; return s.cssText === t ? t : `${t} BUT ${s.cssText}` };
         one = (name, value, ...longs) => {
           s.cssText = ''; s.setProperty(name, value); const v = s.getPropertyValue(name);
           const all = [v, ...longs.map((n) => s.getPropertyValue(n))].join('|');
           d.setAttribute('style', d.getAttribute('style') + ' ');
           return s.getPropertyValue(name) === v ? all : `${all} BUT ${s.getPropertyValue(name)}`;
         }; 1",
    );
    js
}

#[test]
fn a_shorthand_sets_its_longhands() {
    let mut js = checked("");
    check(
        &mut js,
        &[
            ("one('background', 'purple url(a) round left 50px', 'background-position-x', 'background-color', 'background-clip')", "url(\"a\") left 50px round purple|left|purple|border-box"),
            ("one('background', 'none')", "none"),
            ("one('background', 'url(a) center / 1px no-repeat, red')", "url(\"a\") center center / 1px auto no-repeat, red"),
            ("one('border', '1px solid red', 'border-top', 'border-left-color', 'border-image-slice')", "1px solid red|1px solid red|red|100%"),
            ("one('border-image', 'url(a) 1 / 2px stretch', 'border-image-width')", "url(\"a\") 1 / 2px|2px"),
            ("one('border-radius', '1px 2px / 3px', 'border-bottom-left-radius')", "1px 2px / 3px|2px 3px"),
            ("one('font', 'oblique 10deg small-caps 12px/1.5 \"A B\", serif', 'font-style', 'line-height', 'font-kerning')", "oblique 10deg small-caps 12px / 1.5 \"A B\", serif|oblique 10deg|1.5|auto"),
            ("one('font', '75% serif', 'font-size', 'font-stretch')", "75% serif|75%|normal"),
            ("one('font', 'caption', 'font-size')", "caption|"),
            ("one('flex', '1', 'flex-basis') + one('flex-flow', 'wrap column')", "1 1 0%|0%column wrap"),
            ("one('grid-area', 'a / 2', 'grid-row-end', 'grid-column-end')", "a / 2|a|auto"),
            ("one('grid', '[x] \"a  b\" 1fr / auto', 'grid-template-rows', 'grid-template-areas')", "[x] \"a b\" 1fr / auto|[x] 1fr|\"a b\""),
            ("one('grid', 'auto-flow dense 3px / 4px', 'grid-auto-flow', 'grid-auto-rows')", "auto-flow dense 3px / 4px|dense|3px"),
            ("one('animation', 'x 1s -3s both, 4 y', 'animation-name', 'animation-delay', 'animation-composition')", "1s -3s both x, 4 y|x, y|-3s, 0s|replace"),
            ("one('transition', 'opacity 0s 2s, 1s', 'transition-property')", "opacity 0s 2s, 1s|opacity, all"),
            ("one('mask', 'url(a) 0 0 / contain', 'mask-size')", "url(\"a\") 0px 0px / contain|contain"),
            ("one('list-style', 'none inside', 'list-style-type', 'list-style-image')", "inside none|none|none"),
            ("one('text-decoration', 'red wavy underline 2px', 'text-decoration-thickness')", "underline 2px wavy red|2px"),
            ("one('white-space', 'pre', 'white-space-collapse', 'text-wrap-mode')", "pre|preserve|nowrap"),
            ("one('columns', 'auto 3', 'column-count') + one('container', 'a / size', 'container-type')", "3|3a / size|size"),
            ("one('offset', 'top right path(\"M 0 0 H 2\") 1px', 'offset-position', 'offset-rotate')", "right top path(\"M 0 0 H 2\") 1px|right top|auto"),
            ("one('-webkit-line-clamp', '3', 'max-lines', 'line-clamp')", "3|3|3 -webkit-legacy"),
            ("one('margin', 'inherit', 'margin-left') + one('gap', '1px 1px', 'column-gap')", "inherit|inherit1px|1px"),
            ("s.cssText = ''; s.fontVariant = 'none'; [s.fontVariantLigatures, s.fontVariantCaps, s.length].join()", "none,normal,7"),
        ],
    );
}

#[test]
fn longhands_make_up_a_shorthand() {
    let mut js = checked("");
    check(
        &mut js,
        &[
            ("text('border: 1px; border-top: 1px')", "border: 1px;"),
            ("text('border: 1px; border-top: 2px')", "border-width: 2px 1px 1px; border-style: none; border-color: currentcolor; border-image: none;"),
            ("text('border: 1px; border-top: 1px !important')", "border-right: 1px; border-bottom: 1px; border-left: 1px; border-image: none; border-top: 1px !important;"),
            ("text('margin: 1px; margin-left: 2px') + s.margin", "margin: 1px 1px 1px 2px;1px 1px 1px 2px"),
            ("text('padding: 1px !important; padding-left: 2px') + s.getPropertyPriority('padding')", "padding: 1px !important;important"),
            ("text('flex: initial; flex-shrink: 0') + s.flex", "flex-grow: initial; flex-basis: initial; flex-shrink: 0;"),
            ("text('font-size: 1px; font-family: a; line-height: 2')", "font-size: 1px; font-family: a; line-height: 2;"),
            // With a variable only the shorthand is known.
            ("text('border: 1px solid var(--c); border-width: 2px') + s.border + s.borderTopColor", "border: 1px solid var(--c); border-width: 2px;"),
            ("s.cssText = 'background: var(--a)'; [s.background, s.backgroundColor, s.length].join()", "var(--a),,9"),
            ("text('width: 1px; --a: a; all: inherit; height: inherit; color: red') + s.all + s.width", "--a: a; all: inherit; color: red;inherit"),
            ("s.cssText = 'all: revert'; s.removeProperty('all') + s.length", "revert0"),
            ("s.cssText = 'width: 1px; direction: rtl; --x: 1'; s.removeProperty('all'); s.cssText", "direction: rtl; --x: 1;"),
            ("s.cssText = 'border: 1px solid red'; s.removeProperty('border-top') + s.cssText", "1px solid redborder-right: 1px solid red; border-bottom: 1px solid red; border-left: 1px solid red; border-image: none;"),
            // Where a declaration goes, and one name for several.
            ("s.cssText = 'color: red; top: 0'; s.color = 'blue'; s.cssText", "color: blue; top: 0px;"),
            ("s.cssText = 'padding-top: 0; padding-block-start: 2px'; s.paddingTop = '0px'; [...s].join()", "padding-block-start,padding-top"),
            ("text('margin-top: 1px; margin-inline-start: 5px; margin-right: 1px; margin-bottom: 1px; margin-left: 1px').includes('margin: ')", "false"),
            ("s.cssText = ''; s.WebkitAppearance = 'button'; s.appearance = 'bogus'; s.cssText + s.webkitAppearance", "appearance: button;button"),
            ("s.cssText = ''; s.webkitTransform = 'none'; s.wordWrap = 'anywhere'; s.cssText + s.transform + s.webkitTransform", "transform: none; overflow-wrap: anywhere;nonenone"),
        ],
    );
}

/// None of this goes by what a page has put in the place of the methods of arrays.
#[test]
fn shorthands_of_a_page_with_methods_of_its_own() {
    let mut js = checked("");
    check(
        &mut js,
        &[
            ("for (const k of ['push', 'map', 'filter', 'forEach', 'slice', 'some', 'every', 'indexOf', 'concat', Symbol.iterator]) Array.prototype[k] = () => { throw k }; 1", "1"),
            ("s.cssText = 'background: red; font: 1px a; margin: 1px 2px'; s.cssText + s.background", "background: red; font: 1px a; margin: 1px 2px;red"),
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

#[test]
fn rule_comments_before_custom_property_colon() {
    let mut js = sheet("p { & b {} --x/**/: {a:b}; --y /* } */ /**/: {c:d}; & i {} }");
    check(
        &mut js,
        &[
            ("l = s.cssRules[0].cssRules; [...l].map(r => r.constructor.name).join()", "CSSStyleRule,CSSNestedDeclarations,CSSStyleRule"),
            ("l[1].style.getPropertyValue('--x')", "{a:b}"),
            ("l[1].style.getPropertyValue('--y')", "{c:d}"),
        ],
    );
}

#[test]
fn rule_comments_before_layer_statement() {
    let mut js = sheet("p {}");
    check(
        &mut js,
        &[
            ("r = s.cssRules[0]; tryIt(() => r.insertRule('/**/@layer foo;'))", "0"),
            ("r.cssRules[0].constructor.name", "CSSLayerStatementRule"),
            ("r.cssRules[0].cssText", "@layer foo;"),
            ("tryIt(() => r.insertRule(' /* { */ /**/ @layer bar;', 1))", "1"),
            ("r.cssRules[1].cssText", "@layer bar;"),
        ],
    );
}

#[test]
fn rule_comments_do_not_join_names_or_hide_extra_rules() {
    let mut js = sheet("p { & b {} --x/**/y: {a:b}; }");
    check(
        &mut js,
        &[
            ("r = s.cssRules[0]; r.cssRules.length", "1"),
            ("tryIt(() => r.insertRule('/**/@layer foo; @layer bar;'))", "SyntaxError"),
            ("tryIt(() => r.insertRule('/**/@layer ;'))", "SyntaxError"),
            ("tryIt(() => r.insertRule('/**/p/**/q {}'))", "SyntaxError"),
            ("r.cssRules.length", "1"),
        ],
    );
}

#[test]
fn css_lines_heading_dom() {
    let (mut js, _) = page("<h1></h1><h2></h2>");
    check(
        &mut js,
        &[
            ("document.querySelector('h1:heading(+1)').localName", "h1"),
            ("document.querySelectorAll(':heading(-2, /**/+01, 2)').length", "2"),
            ("document.querySelector(':heading(-1, 0)') === null", "true"),
        ],
    );
}

#[test]
fn css_lines_heading_rules() {
    let mut js = sheet("");
    check(
        &mut js,
        &[
            ("s.insertRule('h1:heading(+1) {}')", "0"),
            ("s.cssRules[0].selectorText", "h1:heading(1)"),
            ("s.insertRule(':heading(-2, /**/+01, 2) {}')", "0"),
            ("s.cssRules[0].selectorText", ":heading(-2, 1, 2)"),
        ],
    );
}

#[test]
fn css_lines_invalid_levels() {
    let mut js = sheet("");
    check(
        &mut js,
        &[
            ("bad = ['+', '- 1', '+/**/1', '++1', '1.0', '1e2', '1,', '1 2', '1,,2'].map(x => ':heading(' + x + ')'); bad.every(x => tryIt(() => document.querySelector(x)) === 'SyntaxError')", "true"),
            ("bad.every(x => tryIt(() => s.insertRule(x + ' {}')) === 'SyntaxError')", "true"),
            ("s.cssRules.length", "0"),
        ],
    );
}

#[test]
fn css_lines_string_continuations() {
    let mut js = sheet("");
    check(
        &mut js,
        &[
            (r#"rules = text => { const t = new CSSStyleSheet(); t.replaceSync(text); return [...t.cssRules].map(r => r.selectorText).join() }; rules('p{content:"a\\\r\n}b"} q{}')"#, "p,q"),
            (r#"['\r','\n','\f','\r\n'].every(n => rules("p{content:'a\\" + n + "}b'} q{}") === 'p,q')"#, "true"),
            (r#"rules('p{content:"a\r\n} q{}')"#, "p,q"),
        ],
    );
}

#[test]
fn css_lines_large_levels() {
    let (mut js, _) = page("<style></style><h1></h1>");
    check(
        &mut js,
        &[
            ("document.querySelector(':heading(4294967295)') === null", "true"),
            ("s = document.querySelector('style').sheet; s.insertRule(':heading(4294967295) {}')", "0"),
            ("s.cssRules[0].selectorText", ":heading(4294967295)"),
        ],
    );
}

#[test]
fn namespace_comments_dom() {
    let (mut js, _) = page("<p title=x></p>");
    check(&mut js, &[
        ("document.querySelector('*|/**/p').localName", "p"),
        ("p = document.querySelector('p'); p.matches('*/**/|/**//**/p')", "true"),
        ("p.matches('|/**/p')", "false"),
        ("p.matches('*/**/|/**/*[*/**/|/**/title]')", "true"),
        ("p.matches('[|/**/title|=x]')", "true"),
    ]);
}

#[test]
fn namespace_comments_sheet() {
    let mut js = sheet("");
    check(&mut js, &[
        ("t = new CSSStyleSheet(); t.replaceSync('*|/**/p{}'); t.cssRules.length", "1"),
        ("t.cssRules[0].selectorText", "p"),
        ("s.insertRule(':/**/is(*/**/|/**/p) {}'); s.cssRules[0].selectorText", ":is(p)"),
        ("CSS.supports('selector(*/**/|/**/p)')", "true"),
    ]);
}

#[test]
fn namespace_comments_setter() {
    let mut js = sheet("b{}");
    check(&mut js, &[
        ("r = s.cssRules[0]; r.selectorText = '*|/**/p'; r.selectorText", "p"),
        ("r.selectorText = '|/**/p[*/**/|/**/title]'; r.selectorText", "|p[*|title]"),
        ("r.selectorText = '*/**/|/**/*'; r.selectorText", "*"),
    ]);
}

#[test]
fn namespace_spacing_remains_invalid() {
    let mut js = sheet("b{}");
    check(&mut js, &[
        ("bad = ['*|/**/ p','| /**/p','[*/**/ |a]','[*|/**/ a]','*|/**/','foo/**/|p','p/**/q']; bad.every(x => tryIt(() => document.querySelector(x)) === 'SyntaxError')", "true"),
        ("bad.every(x => tryIt(() => s.insertRule(x + '{}')) === 'SyntaxError')", "true"),
        ("r = s.cssRules[0]; bad.every(x => { r.selectorText = x; return r.selectorText === 'b' })", "true"),
        ("document.querySelector('*/**/ |p') === null", "true"),
    ]);
}

#[test]
fn continued_invalid_branch_dom() {
    let (mut js, _) = page("<p></p>");
    check(&mut js, &[
        (r#"sel = ':is(:bogus[a="x\\\r\n)"], p)'; document.querySelector(sel).localName"#, "p"),
        ("document.querySelector(sel.replace(':is', ':where')).localName", "p"),
    ]);
}

#[test]
fn continued_invalid_branch_cssom() {
    let mut js = sheet("b{}");
    check(&mut js, &[
        (r#"sel = ':is(:bogus[a="x\\\r\n)"], p)'; r = s.cssRules[0]; r.selectorText = sel; r.selectorText"#, ":is(p)"),
        ("t = new CSSStyleSheet(); t.replaceSync(sel + '{}'); t.cssRules[0].selectorText", ":is(p)"),
        ("s.insertRule(sel.replace(':is', ':where') + '{}'); s.cssRules[0].selectorText", ":where(p)"),
        ("CSS.supports('selector(' + sel + ')')", "false"),
        ("tryIt(() => document.querySelector(sel.replace(':is', ':not')))", "SyntaxError"),
        ("tryIt(() => s.insertRule(sel.replace(':is', ':not') + '{}'))", "SyntaxError"),
    ]);
}

#[test]
fn continued_attribute_strings() {
    let mut js = sheet("b{}");
    check(&mut js, &[
        (r#"st.title = 'xy'; lines = ['\r\n', '\r', '\f', '\n']; attr = n => '[title="x\\' + n + 'y"]'; lines.every(n => st.matches(attr(n)))"#, "true"),
        (r#"r = s.cssRules[0]; lines.every(n => { r.selectorText = 'b'; r.selectorText = attr(n); return r.selectorText === '[title="xy"]' })"#, "true"),
        (r#"bad = lines.map(n => '[title="x' + n + 'y"]'); bad.every(x => tryIt(() => st.matches(x)) === 'SyntaxError')"#, "true"),
        ("bad.every(x => tryIt(() => s.insertRule(x + '{}')) === 'SyntaxError')", "true"),
    ]);
}

#[test]
fn inserted_rule_at_comment_eof_does_not_hide_the_next_rule() {
    let mut js = sheet("");
    check(
        &mut js,
        &[
            ("s.insertRule('p{}/*', 0)", "0"),
            ("s.insertRule('b{color:red}', 1)", "1"),
            ("s.cssRules.length", "2"),
            ("copy = new CSSStyleSheet(); copy.replaceSync(st.textContent); copy.cssRules.length", "2"),
            ("[copy.cssRules[0].selectorText, copy.cssRules[1].selectorText, copy.cssRules[1].style.color].join()", "p,b,red"),
        ],
    );
}

#[test]
fn inserted_rule_comments_preserve_token_boundaries() {
    let mut js = sheet("");
    check(
        &mut js,
        &[
            ("tryIt(() => s.insertRule('p{} /**/ b{}'))", "SyntaxError"),
            ("tryIt(() => s.insertRule('p/**/b{}'))", "SyntaxError"),
            ("[s.cssRules.length, st.textContent].join()", "0,"),
            ("s.insertRule('/*before*/ :is(p, *|/**/b) { color: red } /*after*/ /*')", "0"),
            ("s.insertRule('i{}', 1)", "1"),
            ("copy = new CSSStyleSheet(); copy.replaceSync(st.textContent); copy.cssRules.length", "2"),
            ("copy.cssRules[0].style.color", "red"),
            ("copy.cssRules[1].selectorText", "i"),
        ],
    );
}

#[test]
fn inserted_rule_does_not_join_property_name_tokens() {
    let mut js = sheet("");
    check(
        &mut js,
        &[
            ("s.insertRule('p { co/**/lor: red; top/**/: 5px; }')", "0"),
            ("s.cssRules[0].style.top", "5px"),
            ("s.cssRules[0].style.color", ""),
        ],
    );
}
