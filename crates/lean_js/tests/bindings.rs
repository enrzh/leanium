//! The parts of the bindings that have fast paths: live child lists that
//! change while script walks them, `classList.toggle` and `dataset`.
mod common;
use common::*;

#[test]
fn child_lists_follow_changes_made_between_reads() {
    let (mut js, _) = page("<ul id=l>text<li id=a>A<li id=b>B<!--c--><li id=c>C<li id=d>D</ul>");
    check(
        &mut js,
        &[
            ("l.childNodes.length + ' ' + l.children.length", "5 4"),
            ("l.children[2].id + l.childNodes[3].id + l.children[3].id", "ccd"),
            // Reads, a change, reads again: positions must not go stale.
            ("const k = l.children; const before = [k[0].id, k[1].id, k[2].id]; l.insertBefore(k[2], k[0]); before.join() + '|' + [k[0].id, k[1].id, k[2].id, k[3].id].join()", "a,b,c|c,a,b,d"),
            ("l.removeChild(l.children[1]); [l.children.length, l.children[1].id, l.children[2].id, l.children[3]].join()", "3,b,d,"),
            ("l.childNodes[0].nodeType + ':' + l.childNodes[l.childNodes.length - 1].id", "3:d"),
            ("l.appendChild(document.createElement('i')); l.children.length + l.children[3].tagName", "4I"),
            // A long list walked front to back while it changes.
            ("const big = document.createElement('div'); for (let i = 0; i < 1000; i++) { const s = document.createElement('s'); s.id = 's' + i; big.appendChild(s); } let ok = 0; for (let i = 0; i < 1000; i++) { if (big.children[i].id === 's' + i) ok++; if (i % 100 === 0) big.appendChild(big.children[0]), big.insertBefore(big.lastChild, big.firstChild); } ok > 0", "true"),
            // Indexed reads agree with a fresh copy of the same list.
            ("const ref = Array.from(big.childNodes); ref.length === 1000 && ref.every((n, i) => big.children[i] === n && big.childNodes[i] === n)", "true"),
        ],
    );
}

#[test]
fn class_list_toggle_and_friends() {
    let (mut js, _) = page("<p id=p class='a  b'></p>");
    check(
        &mut js,
        &[
            ("p.classList.toggle('c')", "true"),
            ("p.className", "a b c"),
            ("p.classList.toggle('a')", "false"),
            ("p.className", "b c"),
            ("p.classList.toggle('b', true)", "true"),
            ("p.classList.toggle('z', true)", "true"),
            ("p.classList.toggle('c', false)", "false"),
            ("p.className", "b z"),
            (
                "p.classList.contains('z') + ',' + p.classList.contains('q')",
                "true,false",
            ),
            (
                "p.classList.toggle('')",
                "!Uncaught SyntaxError: the token must not be empty",
            ),
            (
                "p.classList.toggle('a b')",
                "!Uncaught InvalidCharacterError: the token must not contain whitespace",
            ),
        ],
    );
}

#[test]
fn dataset_reads_and_writes() {
    let (mut js, _) = page("<p id=p data-id=7 data-foo-bar=x></p>");
    check(
        &mut js,
        &[
            ("p.dataset.id + p.dataset.fooBar", "7x"),
            ("p.dataset.missing", "undefined"),
            (
                "p.dataset.someKey = 'v'; p.getAttribute('data-some-key')",
                "v",
            ),
            ("'someKey' in p.dataset && !('nope' in p.dataset)", "true"),
            ("Object.keys(p.dataset).join()", "id,fooBar,someKey"),
            ("delete p.dataset.id; p.hasAttribute('data-id')", "false"),
            ("p.dataset === p.dataset", "true"),
            (
                "p.dataset.a = 1; p.dataset.a + typeof p.dataset.a",
                "1string",
            ),
        ],
    );
}

/// Getters answer from caches when they can. A loop makes V8 and the caches
/// warm; the answers must still follow every change, and survive a collection
/// that moves the strings and wrappers.
#[test]
fn cached_answers_are_never_stale() {
    let (mut js, _) = page("<div id=a class='x y' title=one><b>1</b>text</div><svg xlink:href=q></svg><p id=q>only</p>");
    run(
        &mut js,
        "var a = document.getElementById('a'), q = document.getElementById('q'), svg = document.querySelector('svg');
         var look = () => [a.id, a.className, a.getAttribute('title'), a.hasAttribute('title'), a.getAttribute('none'),
           a.firstChild && a.firstChild.nodeName, a.lastChild && a.lastChild.data, a.childNodes.length, a.isConnected,
           q.textContent, q.parentNode && q.parentNode.localName, q.previousSibling === svg, document.getElementById('q') === q,
           document.getElementById('new') && 1, a.classList.contains('y'), a.hasAttributes(), a.nodeType, q.firstChild.nodeValue].join();
         var warm = () => { let r; for (let i = 0; i < 5; i++) r = look(); return r; }; 0",
    );
    let first = "a,x y,one,true,,B,text,2,true,only,body,true,true,,true,true,1,only";
    check(
        &mut js,
        &[
            ("warm()", first),
            ("a.title = 'two'; a.className = 'z'; q.textContent = 'other text'; warm()",
             "a,z,two,true,,B,text,2,true,other text,body,true,true,,false,true,1,other text"),
            ("a.setAttribute('none', 'a value of more than sixteen bytes'); a.removeAttribute('title'); a.lastChild.data = ''; warm()",
             "a,z,,false,a value of more than sixteen bytes,B,,2,true,other text,body,true,true,,false,true,1,other text"),
            ("a.setAttribute('none', 'a value of more than sixteen bytez'); a.textContent = ''; svg.remove(); q.id = 'new'; warm()",
             "a,z,,false,a value of more than sixteen bytez,,,0,true,other text,body,false,false,1,false,true,1,other text"),
            ("a.remove(); q.remove(); document.body.append(svg); warm()",
             "a,z,,false,a value of more than sixteen bytez,,,0,false,other text,,false,false,,false,true,1,other text"),
        ],
    );
    let before = run(&mut js, "warm()");
    js.collect_garbage();
    assert_eq!(run(&mut js, "look()"), before);
    check(
        &mut js,
        &[
            // The receiver is checked, whatever is cached.
            ("Object.getOwnPropertyDescriptor(Node.prototype, 'firstChild').get.call({})", "!Uncaught TypeError: Illegal invocation"),
            ("Object.getOwnPropertyDescriptor(Node.prototype, 'firstChild').get.call(Object.create(a))", "!Uncaught TypeError: Illegal invocation"),
            ("Element.prototype.getAttribute.call(document, 'id')", "!Uncaught TypeError: Illegal invocation"),
            // Names in capitals, other types and missing arguments.
            ("a.getAttribute('ID') + a.getAttribute({ toString: () => 'id' }) + a.getAttribute(undefined)", "aanull"),
            ("a.contains(new EventTarget()) + ',' + a.contains(a.childNodes) + ',' + a.contains(null)", "false,false,false"),
            // Script strings that are not in the document stay out of it.
            ("let n = 0; for (let i = 0; i < 5000; i++) n += a.getAttribute('absent' + i) === null; n", "5000"),
        ],
    );
}

/// Known lists and lengths follow the moves of single nodes; whatever order
/// things happen in, they are what a walk over the siblings finds.
#[test]
fn followed_lists_stay_right() {
    let (mut js, _) = page("<ul id=l></ul><ul id=m></ul>");
    let source = "
        const pick = (n) => (seed = seed * 16807 % 2147483647) % n; let seed = 11, bad = '';
        const walk = (p, elements) => { const r = []; for (let c = p.firstChild; c; c = c.nextSibling) if (!elements || c.nodeType === 1) r.push(c); return r; };
        const all = []; for (let i = 0; i < 60; i++) { const n = i % 3 ? document.createElement('li') : document.createTextNode('t' + i); all.push(n); }
        const lists = [l.childNodes, l.children, m.childNodes, m.children];
        const same = (list, want) => list.length === want.length && want.every((n, i) => list[i] === n) && list[want.length] === undefined;
        for (let round = 0; round < 4000 && !bad; round++) {
          const p = pick(2) ? l : m, n = all[pick(60)], kids = p.childNodes;
          switch (pick(8)) {
            case 0: n.remove(); break;
            case 1: p.appendChild(n); break;
            case 2: { const f = document.createDocumentFragment(); f.append(n, all[pick(60)]); p.prepend(f); break; }
            case 3: if (n.parentNode === p) p.replaceChild(all[pick(60)], n); break;
            case 4: if (!pick(20)) p.textContent = ''; break;
            default: p.insertBefore(n, kids[pick(kids.length + 1)] ?? null);
          }
          if (pick(3)) { const at = pick(30), i = pick(4); if (lists[i][at] !== walk(i < 2 ? l : m, i % 2)[at]) bad = 'item ' + round; }
          if (!pick(4)) lists.forEach((list, i) => { if (!same(list, walk(i < 2 ? l : m, i % 2))) bad = 'list ' + i + ' ' + round; });
        }
        bad";
    assert_eq!(run(&mut js, source), "");
}

#[test]
fn setting_the_text_that_is_there() {
    let (mut js, _) = page("<p id=p>x</p>");
    check(
        &mut js,
        &[
            // An unchanged text is left alone, however often it is set.
            ("let n = 0; const o = new MutationObserver(() => 0); o.observe(p, { childList: true, subtree: true, characterData: true }); for (let i = 0; i < 9; i++) p.textContent = 'same'; n = o.takeRecords().length; o.disconnect(); n > 0 && p.textContent", "same"),
            // A text node that script has seen is not reused.
            ("const old = p.firstChild; for (let i = 0; i < 9; i++) p.textContent = 'same'; [old.isConnected, p.firstChild === old, old.data].join()", "false,false,same"),
            ("p.textContent = 'a'; const kid = p.firstChild; for (let i = 0; i < 9; i++) kid.textContent = 'a'; p.firstChild === kid && kid.data", "a"),
            // Half a surrogate pair is kept as U+FFFD, and is not that string.
            ("for (let i = 0; i < 9; i++) p.textContent = '\\ud800'; const t = document.createElement('p'); let s; for (let i = 0; i < 9; i++) { t.textContent = '\\ufffd'; s = t.textContent; } s === '\\ufffd'", "true"),
            ("for (let i = 0; i < 9; i++) p.textContent = ''; p.childNodes.length", "0"),
            ("p.innerHTML = 'a<b>b</b>'; for (let i = 0; i < 9; i++) p.textContent = 'ab'; p.innerHTML", "ab"),
        ],
    );
}

#[test]
fn queries_for_a_tag() {
    let (mut js, _) = page("<div id=d><a><b><a></a></b></a><svg><linearGradient></linearGradient><a></a></svg></div><a id=after></a>");
    check(
        &mut js,
        &[
            ("d.querySelectorAll('a').length", "3"),
            ("d.querySelectorAll('A').length", "2"),
            ("document.querySelectorAll('a')[3] === after", "true"),
            ("[d.querySelectorAll('linearGradient').length, d.querySelectorAll('lineargradient').length].join()", "1,0"),
            ("after.querySelectorAll('a').length + d.querySelectorAll('nope').length", "0"),
        ],
    );
}

#[test]
fn a_dataset_stays_with_its_element() {
    let (mut js, _) = page("<p id=p data-a-b=1></p>");
    check(
        &mut js,
        &[
            ("p.dataset === p.dataset && p.dataset.aB", "1"),
            ("const f = Object.freeze(document.createElement('i')); f.setAttribute('data-x', 'y'); f.dataset === f.dataset && f.dataset.x", "y"),
            ("Object.getOwnPropertyNames(p).length + Object.getOwnPropertySymbols(p).length", "0"),
            ("p.dataset.cD = 2; p.dataset.aB = 3; p.outerHTML", "<p id=\"p\" data-a-b=\"3\" data-c-d=\"2\"></p>"),
            ("p.cloneNode().dataset === p.dataset", "false"),
        ],
    );
}
