//! A document forgets ids and classes that no element has any more; script does
//! not notice. And it does not take names without end.
mod common;

use common::{check, page, page_with, run};
use lean_js::{JsConfig, JsLimits, JsRuntime};

/// A function that brings 1,000 ids, of which only the last stays in use.
const CHURN: &str = "
    let n = 0;
    const many = document.createElement('i');
    function churn() { for (let i = 0; i < 1000; i++) many.id = 'some-name-that-is-long-' + n++; }";

/// A page that forgets names soon, with a function that brings many.
fn forgetful(html: &str) -> JsRuntime {
    let (mut js, _host) = page(html);
    js.run_parser(|doc| doc.set_max_name_bytes(4096));
    run(&mut js, CHURN);
    js
}

/// Has the document forget what is not in use, by nothing but script.
fn forget(js: &mut JsRuntime) {
    let before = js.with_document(|doc| doc.name_sweeps());
    for _ in 0..100 {
        assert_eq!(run(js, "churn()"), "undefined");
        if js.with_document(|doc| doc.name_sweeps()) != before {
            return;
        }
    }
    panic!("nothing was forgotten");
}

fn is_forgotten(js: &JsRuntime, name: &str) -> bool {
    js.with_document(|doc| doc.peek_atom(name).is_none())
}

#[test]
fn class_lists_keep_the_text() {
    let mut js = forgetful("<!DOCTYPE html><p id=p>");
    run(&mut js, "const p = document.getElementById('p'); p.className = 'gone back'; p.className = ''");
    forget(&mut js);
    assert!(is_forgotten(&js, "gone"));
    check(
        &mut js,
        &[
            ("p.classList.add('back'); p.className", "back"),
            ("p.classList.contains('back')", "true"),
            ("document.querySelector('.back') === p", "true"),
            ("p.classList.toggle('back') + p.className", "false"),
            ("p.setAttribute('class', ' a  b\\ta c '); p.classList.add('d'); p.className", "a b c d"),
            ("p.classList.remove('b'); p.className", "a c d"),
            ("p.classList.add('a'); p.className", "a c d"),
            ("p.className = ' a  a '; p.classList.add('a'); p.className", "a"),
            ("p.className = ' a  a '; p.classList.remove('x'); p.className", "a"),
            ("p.classList.remove('a'); p.className + '.'", "."),
        ],
    );
}

#[test]
fn ids_come_back() {
    let mut js = forgetful("<!DOCTYPE html><p>");
    run(
        &mut js,
        "const p = document.querySelector('p'), id = 'some-id';
         const found = () => document.getElementById(id) === p;
         const often = () => { let n = 0; for (let i = 0; i < 100; i++) n += found(); return n; };
         p.id = id",
    );
    check(&mut js, &[("often()", "100"), ("p.id = ''; often()", "0"), ("p.id = id; often()", "100")]);
    // Now without a question in between, so that nobody has asked in vain.
    run(&mut js, "p.id = 'other-id'; document.getElementById('other-id'); p.id = ''");
    forget(&mut js);
    assert!(is_forgotten(&js, "other-id"));
    check(
        &mut js,
        &[
            ("document.getElementById('other-id')", "null"),
            ("p.id = 'other-id'; document.getElementById('other-id') === p", "true"),
        ],
    );
}

/// Shows and hides an element by its names, which the document forgets.
const LATER: &str = "
    const later = document.createElement('x-later'), inner = document.createElement('b');
    later.append(inner);
    const show = () => {
        later.id = 'later'; later.className = 'later on'; inner.className = 'inner';
        later.setAttribute('data-later', '');
        document.body.append(later);
    };
    const hide = () => {
        later.remove();
        later.id = later.className = inner.className = '';
    };";

#[test]
fn selectors_find_names_that_come_later() {
    let mut js = forgetful("<!DOCTYPE html><body><p>");
    run(
        &mut js,
        "const all = ['.later', '#later', '[data-later]', ':is(.later)', 'x-later.on', 'x-later:has(.inner)',
             '.later > .inner', '#later .inner', ':nth-child(n of .later)', 'p + .later:not(.off)'];
         const count = () => {
             const once = () => all.map((s) => document.querySelectorAll(s).length).join('');
             const first = once();
             return [once(), once()].every((s) => s === first) ? first : 'not the same';
         };",
    );
    check(&mut js, &[("count()", "0000000000")]);
    run(&mut js, LATER);
    check(&mut js, &[("count()", "0000000000")]);
    for _ in 0..3 {
        check(&mut js, &[("show(); count()", "1111111111")]);
        forget(&mut js);
        check(&mut js, &[("count()", "1111111111"), ("hide(); count()", "0000000000")]);
        forget(&mut js);
        assert!(is_forgotten(&js, "later") && is_forgotten(&js, "inner"));
        check(&mut js, &[("count()", "0000000000")]);
    }
    // The classes alone change, without a move.
    run(&mut js, "document.body.append(later)");
    for _ in 0..2 {
        forget(&mut js);
        check(
            &mut js,
            &[
                ("later.className = 'later'; document.querySelectorAll('.later').length", "1"),
                ("later.matches('.later') && inner.closest('.later') === later", "true"),
                ("later.className = ''; document.querySelectorAll('.later').length", "0"),
            ],
        );
    }
}

#[test]
fn live_collections_find_names_that_come_later() {
    let mut js = forgetful("<!DOCTYPE html><body><p>");
    run(
        &mut js,
        "const lists = [
             document.getElementsByClassName('later'), document.getElementsByClassName('on later'),
             document.getElementsByTagName('X-Later'), document.getElementsByTagNameNS('*', 'x-later'),
             document.getElementsByName('some-name'),
         ];
         const count = () => lists.map((l) => l.length).join('');",
    );
    check(&mut js, &[("count()", "00000")]);
    run(&mut js, LATER);
    run(&mut js, "later.setAttribute('name', 'some-name')");
    for _ in 0..3 {
        check(&mut js, &[("show(); count()", "11111")]);
        forget(&mut js);
        check(&mut js, &[("count()", "11111"), ("hide(); count()", "00000")]);
        forget(&mut js);
        assert!(is_forgotten(&js, "later"));
        // Read again in between or not.
        check(&mut js, &[("show(); hide(); show(); count()", "11111"), ("hide(); count()", "00000")]);
    }
    run(&mut js, "document.body.append(later)");
    for _ in 0..2 {
        forget(&mut js);
        check(
            &mut js,
            &[
                ("later.className = 'later on'; count()", "11111"),
                ("later.className = 'on'; count()", "00111"),
                ("later.className = ''; count()", "00111"),
            ],
        );
    }
}

#[test]
fn quirks_mode_ignores_the_case_of_names_that_come_later() {
    let mut js = forgetful("<body><p>");
    run(
        &mut js,
        "const p = document.querySelector('p'), list = document.getElementsByClassName('LATER');
         const count = () => '' + list.length + document.querySelectorAll('.LATER').length
             + document.querySelectorAll('p#LATER').length;",
    );
    for _ in 0..2 {
        check(
            &mut js,
            &[("count()", "000"), ("p.id = p.className = 'later'; count()", "111"), ("p.id = p.className = ''; count()", "000")],
        );
        forget(&mut js);
    }
}

#[test]
fn names_of_attributes_stay() {
    let mut js = forgetful("<!DOCTYPE html><p>");
    run(
        &mut js,
        "const u = document.createElement('u'), name = 'data-odd';
         // It is known as a class first, and asked for.
         u.className = name; u.getAttribute(name); u.getAttribute(name);
         u.removeAttribute('class');
         u.setAttribute(name, '1');",
    );
    for _ in 0..2 {
        forget(&mut js);
        check(
            &mut js,
            &[
                ("u.getAttribute(name) + u.hasAttribute('data-' + 'odd')", "1true"),
                ("u.outerHTML", "<u data-odd=\"1\"></u>"),
                ("u.attributes[0].name", "data-odd"),
            ],
        );
    }
    // The same for elements, and for what an observer waits for.
    run(
        &mut js,
        "u.className = 'x-odd data-seen'; u.classList.contains('x-odd'); u.className = '';
         const x = document.createElement('x-odd'), seen = [];
         new MutationObserver((list) => seen.push(...list.map((r) => r.attributeName)))
             .observe(x, { attributeFilter: ['data-seen'] });",
    );
    forget(&mut js);
    check(&mut js, &[("x.setAttribute('data-seen', ''); x.setAttribute('data-not', ''); x.localName", "x-odd")]);
    check(&mut js, &[("seen.join()", "data-seen")]);
}

#[test]
fn a_page_gets_no_names_without_end() {
    let limits = JsLimits {
        names: 20_000,
        ..JsLimits::default()
    };
    let (mut js, _host) = page_with(
        JsConfig {
            limits,
            ..JsConfig::default()
        },
        "<!DOCTYPE html><p>",
    );
    run(
        &mut js,
        "const p = document.querySelector('p'), long = 'l'.repeat(1000);
         const tried = (f) => { try { f(); return 'fine'; } catch (e) { return e.name; } };
         const name = (i) => `x-${i}-` + '-'.repeat(100);
         let made = 0;",
    );
    check(
        &mut js,
        &[
            ("tried(() => { for (;; made++) document.createElement(name(made)); })", "QuotaExceededError"),
            ("made > 50 && made < 200", "true"),
        ],
    );
    for source in [
        "document.createElement(long)",
        "document.createElementNS(null, long)",
        "document.createElementNS('http://www.w3.org/2000/svg', long)",
        "document.createElementNS('urn:' + long, 'a')",
        "p.setAttribute(long, '')",
        "p.toggleAttribute(long)",
        "p.setAttributeNS(null, long, '')",
        "p.setAttributeNS('urn:' + long, 'a:b', '')",
        "document.getElementsByTagName(long)",
        "document.getElementsByTagNameNS('*', long)",
        "document.getElementsByClassName(long)",
        "document.getElementsByName(long)",
        "new MutationObserver(() => {}).observe(p, { attributeFilter: [long] })",
        "customElements.define('x-' + long, class extends HTMLElement {})",
    ] {
        assert_eq!(run(&mut js, &format!("tried(() => {source})")), "QuotaExceededError", "{source}");
    }
    check(
        &mut js,
        &[
            // What is there already goes on.
            ("document.createElement('div').localName", "div"),
            ("document.createElement(name(0)).localName === name(0)", "true"),
            ("p.setAttribute('title', long); p.title === long", "true"),
            ("p.setAttributeNS('http://www.w3.org/1999/xlink', 'xlink:href', ''); p.attributes.length", "2"),
            ("p.innerHTML = '<b>x</b>'; p.textContent", "x"),
            // Looking for something makes no names.
            ("document.querySelectorAll('.' + long).length + '' + document.getElementById(long)", "0null"),
            // Ids and classes can be forgotten.
            ("p.className = long.repeat(20); p.classList.contains(long.repeat(20))", "true"),
            ("document.querySelector('.' + long.repeat(20)) === p", "true"),
            // While it is in use there is no room, and markup may bring names.
            ("tried(() => { p.innerHTML = '<i>x</i>'; })", "QuotaExceededError"),
        ],
    );
}

#[test]
fn names_not_in_use_make_room() {
    let limits = JsLimits {
        names: 100_000,
        ..JsLimits::default()
    };
    let config = JsConfig {
        limits,
        ..JsConfig::default()
    };
    let (mut js, _host) = page_with(config, "<!DOCTYPE html><p>");
    let sweeps = |js: &JsRuntime| js.with_document(|doc| doc.name_sweeps());
    run(&mut js, CHURN);
    run(
        &mut js,
        "const p = document.querySelector('p'), later = document.getElementsByClassName('later');
         const make = (name) => { try { return document.createElement(name).localName; } catch (e) { return e.name; } };
         const found = () => [document.getElementById('some-id') === p, document.querySelector('.later') === p, later.length].join();
         const show = () => { p.id = 'some-id'; p.className = 'later'; return found(); };
         const hide = () => { p.id = p.className = ''; };",
    );
    check(&mut js, &[("show()", "true,true,1"), ("hide(); churn(); churn(); churn()", "undefined")]);
    assert!(js.with_document(|doc| doc.name_bytes()) > limits.names);
    assert_eq!(sweeps(&js), 0);
    // The document makes room, and what script asked for before is looked up
    // again.
    check(&mut js, &[("make('x-new')", "x-new")]);
    assert_eq!(sweeps(&js), 1);
    assert!(is_forgotten(&js, "some-id") && is_forgotten(&js, "later"));
    check(&mut js, &[("show()", "true,true,1"), ("hide(); found()", "false,false,0")]);

    // It cannot while they are in use, and does not try each time.
    run(
        &mut js,
        "const kept = Array.from({ length: 100 }, (_, i) => {
             const b = document.createElement('b');
             b.id = 'k'.repeat(2000) + i;
             return b;
         });",
    );
    for _ in 0..50 {
        check(&mut js, &[("make('x-other')", "QuotaExceededError"), ("make('x-new')", "x-new")]);
    }
    assert_eq!(sweeps(&js), 2);
    check(&mut js, &[("churn(); make('x-other')", "QuotaExceededError"), ("make('x-other')", "QuotaExceededError")]);
    assert_eq!(sweeps(&js), 3);
    check(&mut js, &[("for (const b of kept) b.id = ''; churn(); make('x-other')", "x-other")]);
    assert_eq!(sweeps(&js), 4);
}
