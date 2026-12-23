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

const FOREIGN: &str = "http://www.w3.org/2000/svg";

#[test]
fn lists_by_namespace_are_live() {
    let result = run(&format!(
        "const svg = '{FOREIGN}', html = document.documentElement.namespaceURI, out = [];
         const root = document.body, add = (ns, name) => root.appendChild(document.createElementNS(ns, name));
         const a = add(html, 'img'), b = add(svg, 'img'), c = add(null, 'img'), d = add('urn:x', 'p:img');
         const of = (ns, name) => root.getElementsByTagNameNS(ns, name);
         const lists = [of('*', 'img'), of(html, 'img'), of(svg, 'img'), of(null, 'img'), of('', 'img'),
           of('urn:x', 'img'), of('urn:y', 'img'), of('*', '*'), of(svg, '*'), of('*', 'p:img'), of(html, 'IMG')];
         const show = () => out.push(lists.map((l) => l.length).join(' '));
         show();
         const e = add(svg, 'img'); show();
         add(html, 'IMG'); show();
         b.remove(); d.remove(); show();
         add('urn:y', 'y:img'); show();
         out.push(lists.every((l) => l instanceof HTMLCollection), lists[2][0] === e, of(svg, 'img') === lists[2]);
         out.push(document.getElementsByTagNameNS(svg, 'img')[0] === e);
         out.push(root.getElementsByTagName('p:img').length, root.getElementsByTagName('img').length);
         root.append(d);
         out.push(root.getElementsByTagName('p:img')[0] === d, root.querySelectorAll('img').length, root.querySelectorAll('img').length);
         out.join('; ')"
    ));
    assert_eq!(
        result,
        "4 1 1 1 1 1 0 4 1 0 0; 5 1 2 1 1 1 0 5 2 0 0; 5 1 2 1 1 1 0 6 2 0 1; 3 1 1 1 1 0 0 4 1 0 1; \
         4 1 1 1 1 0 1 5 1 0 1; true; true; true; true; 0; 3; true; 5; 5"
    );
}

#[test]
fn the_document_collects_html_elements_only() {
    let result = run(&format!(
        "const svg = '{FOREIGN}', out = [], root = document.body;
         root.innerHTML = '<img id=i name=n><form name=f></form><a id=l href=x></a><a id=t name=t></a><area id=r href><embed><script></script>';
         for (const name of ['img', 'form', 'a', 'script', 'embed']) {{
           const e = root.appendChild(document.createElementNS(svg, name));
           e.setAttribute('href', 'x'); e.setAttribute('name', 'foreign'); e.id = 'svg-' + name;
         }}
         const names = ['images', 'forms', 'links', 'anchors', 'scripts', 'embeds', 'plugins', 'applets'];
         const sizes = () => names.map((n) => document[n].length).join(' ');
         out.push(sizes(), names.every((n) => document[n] instanceof HTMLCollection && document[n] === document[n]));
         const {{ links, anchors, images }} = document;
         out.push([...links].map((e) => e.id).join());
         l.removeAttribute('href'); t.href = 'y'; t.removeAttribute('name'); l.name = 'q';
         out.push([...links].map((e) => e.id).join(), [...anchors].map((e) => e.id).join());
         root.append(document.createElement('img')); out.push(images.length);
         root.innerHTML = '<a href=x name=y>'; out.push(sizes());
         out.join('; ')"
    ));
    assert_eq!(result, "1 1 2 1 1 1 1 0; true; l,r; t,r; l; 2; 0 0 1 1 0 0 0 0");
}

#[test]
fn collections_have_their_elements_by_name() {
    let result = run(&format!(
        "const out = [], root = document.body, c = root.children;
         root.innerHTML = '<p id=x></p><p name=y></p><p id=x name=item></p><p id=length></p><p id=\"\" name=\"\"></p><p id=0></p>';
         const foreign = root.appendChild(document.createElementNS('{FOREIGN}', 'g'));
         foreign.setAttribute('name', 'z'); foreign.id = 'w';
         out.push(c.x === c[0], c.y === c[1], c.w === foreign, c.z, c.namedItem('z'), c.namedItem('x') === c[0]);
         out.push('x' in c, 'z' in c, '' in c, typeof c.item, c.length, c[0] === root.firstChild, c['0'] === root.firstChild);
         out.push(Object.getOwnPropertyNames(c).join(), Object.keys(c).join());
         const {{ writable, enumerable, configurable, value }} = Object.getOwnPropertyDescriptor(c, 'x');
         out.push(writable, enumerable, configurable, value === c[0]);
         const fails = (f) => {{ try {{ return f(); }} catch (e) {{ return e.name; }} }};
         c.x = 1; delete c.x; c.own = 5;
         out.push(c.x === c[0], c.own, fails(() => {{ 'use strict'; c.x = 1; }}), fails(() => {{ 'use strict'; delete c.x; }}));
         out.push(fails(() => Object.defineProperty(c, 'x', {{ value: 1 }})), c.x === c[0]);
         root.firstChild.id = 'v'; out.push(c.v === c[0], c.x === c[2]);
         out.push(fails(() => HTMLCollection.prototype.x), Object.create(c).v === c[0]);
         out.join('; ')"
    ));
    assert_eq!(
        result,
        "true; true; true; ; ; true; true; false; false; function; 7; true; true; \
         0,1,2,3,4,5,6,x,y,item,length,w; 0,1,2,3,4,5,6; false; false; true; true; \
         true; 5; TypeError; TypeError; TypeError; true; true; true; ; true"
    );
}

#[test]
fn labels_are_node_lists() {
    let result = run(
        "document.body.innerHTML = '<label for=i></label><label><input id=i></label>';
         const { labels } = document.querySelector('input');
         class X extends HTMLElement { static formAssociated = true; constructor() { super(); this.inner = this.attachInternals(); } }
         customElements.define('x-x', X);
         const own = document.body.appendChild(new X()).inner.labels;
         [labels instanceof NodeList, labels.length, labels.item(1).localName, own instanceof NodeList, own.length].join()",
    );
    assert_eq!(result, "true,2,label,true,0");
}

#[test]
fn lists_follow_the_attributes_they_are_for() {
    let result = run(&format!(
        "const out = [], root = document.body, xlink = 'http://www.w3.org/1999/xlink';
         root.innerHTML = '<a id=a name=n class=c href=x></a><p id=b name=n></p><p id=c name=N></p>';
         root.append(document.createElementNS('{FOREIGN}', 'g')); root.lastChild.setAttribute('name', 'n');
         const n = document.getElementsByName('n'), byClass = document.getElementsByClassName('c'), {{ links }} = document;
         const show = () => out.push([n, byClass, links].map((l) => [...l].map((e) => e.id).join('')).join('/'));
         out.push(n instanceof NodeList, document.getElementsByName('n') === n, document.getElementsByName('').length);
         show();
         a.setAttributeNS(xlink, 'x:class', 'c'); a.setAttributeNS(xlink, 'x:href', 'y'); a.setAttributeNS(xlink, 'x:name', 'n'); show();
         a.removeAttributeNS(xlink, 'class'); a.removeAttributeNS(xlink, 'href'); a.removeAttributeNS(xlink, 'name'); show();
         c.setAttribute('name', 'n'); a.removeAttribute('name'); show();
         const p = document.createElement('p'); p.id = 'd'; p.setAttribute('name', 'n'); root.prepend(p); show();
         p.remove(); p.setAttribute('name', 'm'); show();
         out.join('; ')"
    ));
    assert_eq!(result, "true; true; 0; ab/a/a; ab/a/a; ab/a/a; bc/a/a; dbc/a/a; bc/a/a");
}

/// None of these looks at the whole document again for each step.
#[test]
fn collections_stay_cheap() {
    let result = run(
        "const n = 20000, svg = 'http://www.w3.org/2000/svg';
         document.body.innerHTML = '<a href=x name=y><img></a>'.repeat(n);
         const start = Date.now(), images = document.images, g = document.getElementsByTagNameNS(svg, 'g');
         let sum = 0;
         for (let i = 0; i < n; i++) { document.body.append(document.createElementNS(svg, 'g')); sum += images.length + g.length; }
         while (images.length) images[images.length - 1].remove();
         const { links } = document, named = document.getElementsByName('y');
         while (links.length) { links[links.length - 1].removeAttribute('href'); sum++; }
         while (named.length) { named[0].name = 'z'; sum++; }
         const time = Date.now() - start;
         [sum, time < 5000 || time].join()",
    );
    assert_eq!(result, "600050000,true");
}

#[test]
fn methods_need_their_arguments() {
    let (mut js, _) = page("<p id=p>");
    let source = "const x = new DOMParser().parseFromString('<a/>', 'text/xml');
        [[document, 'getElementsByTagNameNS', 'a'], [p, 'getElementsByTagNameNS', 'a'], [x, 'getElementsByTagNameNS', 'a'],
         [document, 'getElementsByName'], [Document.prototype.getElementsByTagNameNS, 'call', null, 'a', 'b'], [Element.prototype.getElementsByTagNameNS, 'call', null, 'a', 'b'], [Document.prototype.getElementsByName, 'call', null, 'a'], [document, 'getElementsByTagName'], [p, 'getElementsByClassName'],
         [document, 'querySelector'], [document, 'querySelectorAll'], [p, 'matches'], [p, 'closest'], [p, 'getAttribute'],
         [p, 'setAttribute', 'a'], [p, 'hasAttribute'], [p, 'appendChild'], [p, 'insertBefore', p], [p, 'contains'],
         [document.getElementsByTagName('p'), 'item'], [document.getElementsByTagName('p'), 'namedItem'], [p.childNodes, 'item']]
          .filter(([on, name, ...rest]) => { try { on[name](...rest); return true } catch (e) { return !(e instanceof TypeError) } }).map((c) => c[1]).join()";
    assert_eq!(js.eval(source, "").unwrap().to_string(), "");
    let source = "[document.getElementsByTagNameNS.length, p.getElementsByTagNameNS.length, document.getElementsByName.length, p.getAttribute(undefined), p.contains(null)].join()";
    assert_eq!(js.eval(source, "").unwrap().to_string(), "2,2,1,,false");
}
