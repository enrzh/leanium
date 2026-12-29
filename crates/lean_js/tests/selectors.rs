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

/// Matching goes one stack frame deeper with each combinator, so there is a limit
/// for what is in one selector, wherever it is. The style engine has the same.
#[test]
fn long_selectors_are_refused() {
    let (mut js, _) = page("<style></style><div id=d></div>");
    js.eval(
        "const chain = (n, by) => Array(n).fill('p').join(by);
         document.body.append(...Array.from({ length: 600 }, () => document.createElement('p')));
         let deep = document.getElementById('d');
         for (let i = 0; i < 600; i++) deep = deep.appendChild(document.createElement('p'));
         const last = document.body.lastChild;
         const ask = (s) => [() => document.querySelector(s), () => document.querySelectorAll(s), () => last.matches(s), () => deep.closest(s)]
           .map((f) => { try { f(); return 1 } catch (e) { return e.name === 'SyntaxError' ? 0 : e } }).join('')",
        "test",
    )
    .unwrap();
    let around = [
        ("", ""),
        (":is(", ")"),
        (":where(a, ", ")"),
        ("p:not(", ")"),
        ("p:has(", ")"),
        (":nth-child(1 of ", ")"),
        (":not(:is(", "))"),
        ("i ~ p:is(b, :not(", "))"),
        // Never matches, and goes on with each candidate.
        ("u ~ ", ""),
        ("u ", ""),
    ];
    for by in [" ", ">", "+", "~"] {
        for (open, close) in around {
            let mut ask = |n: usize| js.eval(&format!("ask({open:?} + chain({n}, {by:?}) + {close:?})"), "").unwrap().to_string();
            assert_eq!(ask(200), "1111", "{open}{by}");
            assert_eq!(ask(300), "0000", "{open}{by}");
            assert_eq!(ask(100_000), "0000", "{open}{by}");
        }
    }
    check(
        &mut js,
        &[
            // One in the other counts as one, those beside each other do not.
            ("ask(`:is(${chain(150, '~')}, ${chain(150, ' ')})`)", "1111"),
            ("ask(`${chain(150, '~')}:is(${chain(150, ' ')})`)", "0000"),
            ("ask(Array(300).fill(chain(20, ' ')).join())", "1111"),
            // Nor does it matter how many there are, up to a point.
            ("ask(`:is(${Array(3000).fill('a').join()})`)", "1111"),
            ("ask(`:is(${Array(5000).fill('a').join()})`)", "0000"),
            ("ask(Array(20000).fill('a').join())", "1111"),
            ("ask('.a'.repeat(500)) + ask('.a'.repeat(100000))", "11110000"),
            ("ask(':host(' + '.a'.repeat(200) + ')') + ask(':host(' + '.a'.repeat(100000) + ')')", "11110000"),
            // What is not valid in a forgiving list is of no matter still.
            ("ask(`:is(${chain(200, '~')} 5, a)`)", "1111"),
        ],
    );
}

/// Neither do many selectors in each other need much of the stack, nor those for
/// `insertRule`, also if script has used up most of it.
#[test]
fn deep_selectors_are_refused() {
    let (mut js, _) = page("<style></style>");
    let source = "const sheet = document.querySelector('style').sheet, long = Array(250).fill('p').join('~'), said = new Set();
        document.body.append(...Array.from({ length: 600 }, () => document.createElement('p')));
        const ways = [(s) => document.querySelector(s), (s) => sheet.insertRule(s + '{}'), (s) => { sheet.insertRule('a {}'); sheet.cssRules[0].selectorText = s; return sheet.cssRules[0].selectorText === 'a' ? 'kept' : 'set' }];
        const all = () => { for (const name of [':is', ':not', ':has', ':where', ':host', ':host-context', ':nth-child', '::slotted', '::cue'])
          for (const end of [')', '', '~a)']) for (const way of ways) {
            const open = name + (name === ':nth-child' ? '(1 of ' : '(');
            try { said.add(way(open.repeat(100000) + 'a' + end.repeat(100000))) } catch (e) { said.add(e.name) } } };
        all();
        const down = () => { try { down() } catch { try { document.querySelectorAll(long + ',' + `:not(${long})`) } catch (e) { said.add(e.name) } } };
        down(); [...said].filter((s) => !['SyntaxError', 'RangeError', 'kept', null, 0].includes(s)).join()";
    assert_eq!(js.eval(source, "test").unwrap().to_string(), "");
    assert_eq!(js.eval("1 + 1", "").unwrap().to_string(), "2");
}

#[test]
fn regression_nth_whitespace_cannot_join_digits() {
    let (mut js, _) = page("<body><p></p><p></p>");
    assert_eq!(
        run(&mut js, r#"
        ['2n - 1', 'n- 1 2', 'n+ 1 2', 'n + +2', '-n + 2'].map(expr => {
            try { return document.querySelectorAll('p:nth-child(' + expr + ')').length; }
            catch (e) { return e.name; }
        }).join(',')
    "#),
        "1,SyntaxError,SyntaxError,SyntaxError,2"
    );
}

#[test]
fn webstates_part_states_and_boundaries() {
    let (mut js, _) = page("<style></style><x-a></x-a>");
    check(&mut js, &[
        ("const sheet = document.querySelector('style').sheet;
          function accepts(s) {
            const query = document.querySelector(s);
            const i = sheet.insertRule(s + '{}');
            return query === null && sheet.cssRules[i].selectorText === s;
          }
          [':disabled', ':checked', ':is(:focus)', ':where(:hover)', ':lang(en)', ':dir(ltr)',
           ':is(:where(:focus), :hover):enabled'].every(p => accepts('x-a::part(foo)' + p))", "true"),
        ("function rejects(s) {
            try { document.querySelector(s); return false } catch(e) { if(e.name !== 'SyntaxError') throw e }
            try { sheet.insertRule(s + '{}'); return false } catch(e) { return e.name === 'SyntaxError' }
          }
          [':first-child', ':has(b)', ':not(.x)', ':where(:hover).x', ':is(:focus) > p',
           ':is(:focus)#id', ':is(:focus)[a]', ':is(:focus)::part(y)'].every(p => rejects('x-a::part(foo)' + p))", "true"),
    ]);
}

#[test]
fn webstates_nth_whitespace() {
    let (mut js, _) = page("<style></style><p id=a></p><p id=b></p>");
    check(&mut js, &[
        ("const s = 'p:nth-child(1\\nOF\\tp)';
          const sheet = document.querySelector('style').sheet;
          [document.querySelector(s).id, sheet.cssRules[sheet.insertRule(s + '{}')].selectorText].join()", "a,p:nth-child(1 of p)"),
    ]);
}

#[test]
fn webstates_nth_large_difference() {
    let (mut js, _) = page("<p id=a></p><p id=b></p>");
    check(&mut js, &[
        ("[...document.querySelectorAll('p:nth-child(2n-2147483647)')].map(e => e.id).join()", "a"),
    ]);
}

#[test]
fn webstates_supports_is_strict_but_rules_are_forgiving() {
    let (mut js, _) = page("<style></style><p></p>");
    check(&mut js, &[
        ("const sheet = document.querySelector('style').sheet;
          const selectors = ['::part(key):where(button, :hover)', '::part(key):is([id])',
            ':where(::before)', ':is(,,,)', ':host(:where(p b))', ':has(:is(:has(b)))'];
          selectors.every(s => !CSS.supports('selector(' + s + ')') &&
            document.querySelector(s) === null && sheet.cssRules[sheet.insertRule(s + '{}')].selectorText === s.replace(',,,', ', , , '))", "true"),
        ("CSS.supports('selector(::part(key):is(:focus, :disabled))')", "true"),
        ("document.querySelector(':is(::before, p)').localName", "p"),
    ]);
}

#[test]
fn webstates_forgiving_lists_respect_context() {
    let (mut js, _) = page("<div><p><b></b></p></div>");
    check(&mut js, &[
        ("document.querySelector('div:has(:is(:has(b)))') === null", "true"),
        ("document.querySelector('div:has(:is(:has(b), p))').localName", "div"),
        ("const bad = ':is([x)';
          try { document.querySelector(bad); 'accepted' } catch(e) { e.name }", "SyntaxError"),
    ]);
}

#[test]
fn shadow_selector_arguments_agree_in_dom_and_cssom() {
    let (mut js, _) = page("<style></style><div></div>");
    let wrong = run(&mut js, r#"
        const sheet = document.querySelector('style').sheet;
        const valid = [
            ':active-view-transition-type(*)', '::part(x):active-view-transition-type(*)',
            '::part(x):target', '::part(x):past', '::part(x):future',
            '::part(x):active-view-transition', '::part(x):active-view-transition-type(foo)',
            '::part(x):active-view-transition-type(foo, bar)', '::part(x y):state(--0)',
            ':state(  ready  )', ':host(:has(section h1)) div',
            ':host(:has(> section + article, div p))', ':host(:not(:has(div > b)))'
        ];
        const invalid = [
            '::part(x):first-child', '::part(x):has(a)', ':host(section h1)',
            ':host(:has(a b) div)', ':host(:has(a:has(b)))', ':host(:has(>))',
            ':state(0)', '::part(x):state(0)', '::part(x):state(foo())',
            ':state()', ':state(a b)', ':state(a,b)', ':state("foo")',
            ':active-view-transition-type(*, foo)', ':active-view-transition-type(foo, NoNe)',
            ':active-view-transition-type(-UA-test)', ':active-view-transition-type(inherit)',
            ':active-view-transition-type(0)', ':active-view-transition-type(foo bar)',
            ':active-view-transition-type(foo,)', '::part(x):active-view-transition-type(foo,,bar)'
        ];
        function parses(f) {
            try { f(); return true }
            catch (e) { if (e.name !== 'SyntaxError') throw e; return false }
        }
        [...valid, ...invalid].map(s => {
            const results = [parses(() => document.querySelector(s)),
                parses(() => sheet.insertRule(s + '{}')), CSS.supports('selector(' + s + ')')];
            return results.every(v => v === valid.includes(s)) ? '' : s + ' ' + results;
        }).filter(Boolean).join('; ')
    "#);
    assert_eq!(wrong, "");
}

#[test]
fn legacy_part_cssom() {
    let (mut js, _) = page("<style></style>");
    check(&mut js, &[
        ("const sheet = document.querySelector('style').sheet;
          ['before','after','first-line','first-letter'].every(name => {
            const i = sheet.insertRule('x-a::part(x):' + name + '{}');
            return sheet.cssRules[i].selectorText === 'x-a::part(x)::' + name;
          })", "true"),
        ("!CSS.supports('selector(x-a::part(x):before())') &&
          !CSS.supports('selector(x-a::part(x):is(:before))')", "true"),
    ]);
}

#[test]
fn legacy_part_dom() {
    let (mut js, _) = page("<x-a></x-a>");
    check(&mut js, &[
        ("['before','after','first-line','first-letter'].every(name =>
            document.querySelector('x-a::part(x):' + name) === null)", "true"),
        ("[':before()', ':not(:before)', ':before:after'].every(s => {
            try { document.querySelector('x-a::part(x)' + s); return false }
            catch(e) { return e.name === 'SyntaxError' }
          })", "true"),
    ]);
}

#[test]
fn legacy_part_list_comments() {
    let (mut js, _) = page("<style>b {}</style><p></p>");
    check(&mut js, &[
        ("const rule = document.querySelector('style').sheet.cssRules[0];
          rule.selectorText = ':is(:bogus/*]*/, p)';
          rule.selectorText", ":is(p)"),
        ("rule.selectorText = ':where(:bogus/*), [ **/, p)';
          rule.selectorText", ":where(p)"),
        ("rule.selectorText = ':is(:bogus], b)';
          rule.selectorText", ":where(p)"),
        ("document.querySelector(':is(:bogus/*]*/, p)').localName", "p"),
    ]);
}

#[test]
fn css_strings_forgiving_branches() {
    let (mut js, _) = page("<style>b {}</style><p></p>");
    check(&mut js, &[
        (r#"document.querySelector(':is(:bogus/*]*/, p, [data-x="/*"])').localName"#, "p"),
        (r#"const rule = document.querySelector('style').sheet.cssRules[0];
            const q = String.raw`:where(:bogus\]/*), [ **/, p, [data-x='a\'/*'])`;
            rule.selectorText = q;
            document.querySelector(q).matches(rule.selectorText) && !CSS.supports('selector(' + q + ')')"#, "true"),
        (r#"const saved = rule.selectorText;
            [':is(:bogus/*]*/], p, [data-x="/*"])', ':not(:bogus/*]*/, p)'].every(s => {
                rule.selectorText = s;
                try { document.querySelector(s); return false }
                catch(e) { return e.name === 'SyntaxError' && rule.selectorText === saved }
            })"#, "true"),
    ]);
}

#[test]
fn css_strings_compound_dom() {
    let (mut js, _) = page("<p class=x data-x='/*'></p>");
    check(&mut js, &[
        (r#"document.querySelector('p/**/.x[data-x="/*"]').localName"#, "p"),
        (r#"document.querySelector('p/**/ .x[data-x="/*"]') === null"#, "true"),
        (r#"document.querySelector('p/**/.x[data-x="/**/"]') === null"#, "true"),
    ]);
}

#[test]
fn css_strings_compound_cssom() {
    let (mut js, _) = page("<style>b {}</style><p class=x data-x='/*'></p>");
    check(&mut js, &[
        (r#"const rule = document.querySelector('style').sheet.cssRules[0];
            rule.selectorText = 'p/**/.x[data-x="/*"]';
            rule.selectorText"#, r#"p.x[data-x="/*"]"#),
        (r#"CSS.supports('selector(p/**/.x[data-x="/*"])')"#, "true"),
        (r#"!CSS.supports('selector(p/**/q)')"#, "true"),
    ]);
}

#[test]
fn css_strings_escaped_delimiters() {
    let (mut js, _) = page("<style>b {}</style><p class='a/ x'></p>");
    check(&mut js, &[
        (r#"const q = String.raw`.a\//**/.x`;
            const rule = document.querySelector('style').sheet.cssRules[0];
            rule.selectorText = q;
            document.querySelector(q).matches(rule.selectorText)"#, "true"),
        (r#"const bad = 'p/**/q';
            try { document.querySelector(bad); 'accepted' } catch(e) { e.name }"#, "SyntaxError"),
    ]);
}

#[test]
fn css_strings_insert_rule() {
    let (mut js, _) = page("<style></style><p class=x data-x='/*'></p>");
    check(&mut js, &[
        (r#"const sheet = document.querySelector('style').sheet;
            const q = 'p/*]*/.x[data-x="/*"]';
            sheet.cssRules[sheet.insertRule(q + '{}')].selectorText"#, r#"p.x[data-x="/*"]"#),
        (r#"CSS.supports('selector(' + q + ')')"#, "true"),
        (r#"try { sheet.insertRule('p/**/q{}'); 'accepted' } catch(e) { e.name }"#, "SyntaxError"),
    ]);
}

#[test]
fn css_strings_argument_tokens() {
    let (mut js, _) = page("<style>b {}</style><p class=x></p>");
    check(&mut js, &[
        (r#"const rule = document.querySelector('style').sheet.cssRules[0];
            const q = 'p:nth-child(1/*)*/ of .x)';
            rule.selectorText = q;
            document.querySelector(q).matches(rule.selectorText)"#, "true"),
        (r#"const bad = ':state(a/**/b)';
            try { document.querySelector(bad); 'accepted' } catch(e) { e.name }"#, "SyntaxError"),
        ("!CSS.supports('selector(' + bad + ')')", "true"),
    ]);
}

#[test]
fn css_strings_token_boundaries() {
    let (mut js, _) = page("<style></style>");
    let wrong = run(&mut js, r#"
        const sheet = document.querySelector('style').sheet;
        function rejected(f) {
            try { f(); return false } catch(e) { return e.name === 'SyntaxError' }
        }
        ['p/**/q', ':state(a/**/b)', ':active-view-transition-type(a/**/b)'].map(s => [
            rejected(() => document.querySelector(s)), rejected(() => sheet.insertRule(s + '{}')),
            !CSS.supports('selector(' + s + ')')
        ].every(Boolean) ? '' : s).filter(Boolean).join()
    "#);
    assert_eq!(wrong, "");
}

#[test]
fn css_strings_supports() {
    let (mut js, _) = page("<p></p>");
    check(&mut js, &[
        (r#"CSS.supports('selector(p/*]*/.x[data-x="/*"])')"#, "true"),
        (r#"CSS.supports('selector(:is(p/*)*/, [a="/*"]))')"#, "true"),
        (r#"!CSS.supports('selector(:is(p/*)*/], [a="/*"]))')"#, "true"),
    ]);
}

#[test]
fn css_strings_comments_between_tokens() {
    let (mut js, _) = page("<style>b {}</style><p class=x></p>");
    check(&mut js, &[
        (r#"const rule = document.querySelector('style').sheet.cssRules[0];
            const q = 'p./**/x:/**/is(p)';
            rule.selectorText = q;
            document.querySelector(q).matches(rule.selectorText)"#, "true"),
    ]);
}

#[test]
fn css_strings_part_names() {
    let (mut js, _) = page("<style>b {}</style><p></p>");
    check(&mut js, &[
        (r#"const rule = document.querySelector('style').sheet.cssRules[0];
            document.querySelector('::part(a/**/b)') === null"#, "true"),
        (r#"rule.selectorText = '::part(a/**/b)'; rule.selectorText"#, "::part(a b)"),
    ]);
}

#[test]
fn css_strings_heading_level() {
    let (mut js, _) = page("<p></p>");
    check(&mut js, &[
        (r#"document.querySelector('p:heading(1/**/)') === null"#, "true"),
    ]);
}

#[test]
fn webtext_null_and_eof_escape() {
    let (mut js, _) = page("<!doctype html><p>");
    check(&mut js, &[(r##"(() => {
        const p = document.querySelector('p');
        p.id = 'a\\';
        if (p.matches('#a\\')) return false;
        p.id = 'a\ufffd';
        return p.matches('#a\\') && document.querySelector('#a\0') === p &&
            p.matches('[id="a\0"]') && p.matches('#a\\0');
    })()"##, "true")]);
}

#[test]
fn webtext_id_units_are_distinct_from_replacement_characters() {
    let (mut js, _) = page("<!doctype html><div><i></i><b></b></div>");
    check(&mut js, &[(r##"(() => {
        const div = document.querySelector('div'), first = div.firstChild, last = div.lastChild;
        last.id = 'x\ufffd';
        for (const unit of ['\ud800', '\udfff']) {
            const id = 'x' + unit, css = '#x\\' + unit.charCodeAt(0).toString(16);
            first.id = id;
            if (div.querySelector(css) !== last || document.querySelector(css) !== last ||
                first.matches(css) || document.querySelectorAll(css).length !== 1 ||
                first.id !== id || first.getAttribute('id') !== id || first.cloneNode().id !== id ||
                document.getElementById(id) !== first || document.getElementById(last.id) !== last) return false;
            first.setAttribute('id', last.id);
            if (!first.matches(css) || document.querySelector(css) !== first) return false;
            first.setAttributeNS(null, 'id', id);
            if (first.matches(css)) return false;
            first.removeAttribute('id');
            if (first.id !== '' || document.getElementById(id)) return false;
        }
        return true;
    })()"##, "true")]);
}
