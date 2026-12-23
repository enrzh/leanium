//! Selectors and live collections against a plain walk of the tree, while the
//! tree changes at random. What the engine remembers between two questions must
//! never show.

mod common;
use common::*;

fn run(source: &str) -> String {
    let (mut js, _) = page("<!DOCTYPE html><body></body>");
    js.eval(source, "test").expect("no exception").to_string()
}

/// Plain versions of everything, in script, over `nodes()`.
const PLAIN: &str = r#"
  let seed = 7;
  const random = (n) => (seed = (seed * 1103515245 + 12345) % 2147483648) % n;
  const root = document.body.appendChild(document.createElement('main'));
  const nodes = (at = root) => { const out = []; for (let c = at.firstChild; c; c = c.nextSibling) { out.push(c, ...nodes(c)); } return out; };
  const elements = () => nodes().filter((n) => n.nodeType === 1);
  const before = (e, f) => { let k = 0; for (let s = e.previousSibling; s; s = s.previousSibling) if (s.nodeType === 1 && f(s)) k++; return k; };
  const after = (e, f) => { let k = 0; for (let s = e.nextSibling; s; s = s.nextSibling) if (s.nodeType === 1 && f(s)) k++; return k; };
  const has = (e, c) => (e.getAttribute('class') ?? '').split(' ').includes(c);
  const any = () => true;
  const plain = {
    ':nth-child(2n+1)': (e) => before(e, any) % 2 === 0,
    ':nth-child(3)': (e) => before(e, any) === 2,
    ':nth-last-child(3n+2)': (e) => after(e, any) % 3 === 1,
    'b:nth-of-type(even)': (e) => e.localName === 'b' && before(e, (s) => s.localName === 'b') % 2 === 1,
    ':nth-last-of-type(-n+20)': (e) => after(e, (s) => s.localName === e.localName) < 20,
    ':only-of-type': (e) => before(e, (s) => s.localName === e.localName) + after(e, (s) => s.localName === e.localName) === 0,
    '.x ~ i': (e) => e.localName === 'i' && before(e, (s) => has(s, 'x')) > 0,
    '.y .x': (e) => { if (!has(e, 'x')) return false; for (let p = e.parentElement; p; p = p.parentElement) if (has(p, 'y')) return true; return false; },
    'b:has(~ .x)': (e) => e.localName === 'b' && after(e, (s) => has(s, 'x')) > 0,
    ':has(.x)': (e) => nodes(e).some((n) => n.nodeType === 1 && has(n, 'x')),
    ':has(> .y)': (e) => [...e.childNodes].some((n) => n.nodeType === 1 && has(n, 'y')),
    '.x': (e) => has(e, 'x'),
    'b': (e) => e.localName === 'b',
  };
  const live = { '.x': root.getElementsByClassName('x'), 'b': root.getElementsByTagName('b') };
  const both = root.getElementsByClassName('x y'), everything = root.getElementsByTagName('*');
  const same = (what, a, b) => { a = [...a]; if (a.length !== b.length || a.some((e, i) => e !== b[i])) throw new Error(`${what}: ${a.length} instead of ${b.length}, step ${step}`); };
  let step = 0;
  const check = () => {
    const all = elements();
    for (const s of Object.keys(plain)) {
      const right = all.filter(plain[s]);
      same(s, root.querySelectorAll(s), right);
      same(s + ' again', root.querySelectorAll(s), right);
      same(s + ' matches', all.toReversed().filter((e) => e.matches(s)).toReversed(), right);
      if (root.querySelector(s) !== (right[0] ?? null)) throw new Error(`first ${s}, step ${step}`);
      if (live[s]) same('live ' + s, live[s], right);
    }
    same('x y', both, all.filter((e) => has(e, 'x') && has(e, 'y')));
    same('*', everything, all);
  };
  const classes = ['', 'x', 'y', 'x y', 'z', 'yx'];
  const make = () => {
    if (random(6) === 0) return document.createTextNode('t');
    const e = document.createElement(['b', 'i', 'p'][random(3)]);
    if (random(2)) e.className = classes[random(6)];
    return e;
  };
  const change = () => {
    const all = elements();
    const at = all[random(all.length)] ?? root;
    switch (random(9)) {
      case 0: case 1: at.appendChild(make()); break;
      case 2: root.appendChild(make()); break;
      case 3: at.parentNode.insertBefore(make(), at); break;
      case 4: if (random(3) === 0) at.remove(); break;
      case 5: at.className = classes[random(6)]; break;
      case 6: { const to = all[random(all.length)] ?? root; if (!at.contains(to)) to.insertBefore(at, to.childNodes[random(to.childNodes.length + 1)] ?? null); break; }
      case 7: { const f = document.createDocumentFragment(); const e = make(); if (e.nodeType === 1) e.append(make(), make()); f.append(make(), e, make()); at.insertBefore(f, at.firstChild); break; }
      case 8: if (random(8) === 0) at.innerHTML = '<b class=x><i></i></b><i class="x y"></i>'; else at.removeAttribute('class'); break;
    }
  };
"#;

#[test]
fn matches_a_plain_walk_while_the_tree_changes() {
    let steps = "for (; step < 400; step++) { change(); if (step % 3 === 0) check(); } check(); elements().length > 100";
    assert_eq!(run(&format!("{{{PLAIN}{steps}}}")), "true");
}

/// Long lists and deep trees, where positions and answers are remembered.
#[test]
fn matches_a_plain_walk_in_long_lists() {
    let source = "for (let i = 0; i < 300; i++) root.appendChild(make());
        let deep = root; for (let i = 0; i < 60; i++) deep = deep.appendChild(document.createElement(i % 7 ? 'b' : 'p'));
        check(); for (; step < 60; step++) { change(); check(); } true";
    assert_eq!(run(&format!("{{{PLAIN}{source}}}")), "true");
}

/// Nodes that are gone must not answer for new ones with their ids.
#[test]
fn ids_of_freed_nodes_are_new_to_selectors() {
    let source = "{
        let bad = 0;
        for (let round = 0; round < 50; round++) {
          let host = document.createElement('div');
          for (let i = 0; i < 40; i++) host.appendChild(document.createElement(i === round % 40 ? 'b' : 'i'));
          for (const [i, e] of [...host.children].entries()) {
            if (e.matches(':nth-child(odd)') !== (i % 2 === 0)) bad++;
            if (e.matches('b ~ *') !== (i > round % 40)) bad++;
            if (e.matches(':nth-last-of-type(1)') !== (e.nextElementSibling === null || e.localName === 'b' || (round % 40 === 39 && i === 38))) bad++;
          }
          if (host.matches(':has(b)') !== true || host.getElementsByTagName('b').length !== 1) bad++;
          document.body.innerHTML = '';
          document.body.appendChild(host);
          host = null;
          document.body.textContent = '';
        }
        bad
    }";
    assert_eq!(run(source), "0");
}

/// `:scope` and the focus are not part of the tree.
#[test]
fn answers_that_depend_on_more_than_the_tree() {
    let source = "{
        document.body.innerHTML = `<div id=a>${'<i></i>'.repeat(40)}<input id=x><u></u></div><div id=b></div>`;
        const [a, b, u] = [document.getElementById('a'), document.getElementById('b'), document.querySelector('u')];
        const x = document.getElementById('x'), out = [];
        out.push(u.matches(':focus ~ u'), a.matches(':has(:focus)'));
        x.focus();
        out.push(u.matches(':focus ~ u'), a.matches(':has(:focus)'), a.querySelectorAll(':scope > i').length, b.querySelectorAll(':scope > i').length);
        x.blur();
        out.push(u.matches(':focus ~ u'), a.matches(':has(:focus)'), a.querySelectorAll(':scope > i').length);
        out.join()
    }";
    assert_eq!(run(source), "false,false,true,true,40,0,false,false,40");
}
