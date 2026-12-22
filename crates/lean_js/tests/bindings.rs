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
            ("p.classList.contains('z') + ',' + p.classList.contains('q')", "true,false"),
            ("p.classList.toggle('')", "!Uncaught SyntaxError: the token must not be empty"),
            ("p.classList.toggle('a b')", "!Uncaught InvalidCharacterError: the token must not contain whitespace"),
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
            ("p.dataset.someKey = 'v'; p.getAttribute('data-some-key')", "v"),
            ("'someKey' in p.dataset && !('nope' in p.dataset)", "true"),
            ("Object.keys(p.dataset).join()", "id,fooBar,someKey"),
            ("delete p.dataset.id; p.hasAttribute('data-id')", "false"),
            ("p.dataset === p.dataset", "true"),
            ("p.dataset.a = 1; p.dataset.a + typeof p.dataset.a", "1string"),
        ],
    );
}
