// Has the browser keep `localStorage` and `sessionStorage`. See
// `web_storage.rs`. Runs before any script of the page, within the prelude,
// whose `stores`, `internals`, `tellHost` and `href` it uses.
//
// What an area holds is asked for when script first looks at it. The question
// goes to `WebStorage::told`, and so do changes. Texts travel as JSON, which
// keeps lone surrogates; nobody outside takes them apart.
//
// With `index`, it is called later: another page has changed an area. Without
// `change`, nobody knows how. If `index` is `null`, `change` says whether the document
// has an origin like no other, which has no storage.
(function (index, change) {
  'use strict';
  const { parse, stringify } = JSON;
  const { set, delete: remove, clear } = Map.prototype;
  const { apply } = Reflect;
  const names = ['localStorage', 'sessionStorage'];
  // Shared with the other documents of the origin.
  const made = stores.made ??= { __proto__: null };
  const fill = (area, i) => {
    const items = parse(tellHost('storage items', i) || '[]');
    for (let at = 0; at < items.length; at++) {
      const k = items[at][0];
      const v = items[at][1];
      apply(set, area.items, [k, v]);
      area.length += k.length + v.length;
    }
  };
  if (index !== null) {
    const name = names[index];
    const area = made[name];
    if (change === undefined) {
      if (area) {
        apply(clear, area.items, []);
        area.length = 0;
        fill(area, index);
      }
      return;
    }
    const { 0: key, 1: old, 2: now, 3: url } = parse(change);
    if (area) {
      if (key === null) {
        apply(clear, area.items, []);
        area.length = 0;
      } else {
        const known = area.items.get(key);
        if (known !== undefined) area.length -= key.length + known.length;
        if (now === null) apply(remove, area.items, [key]);
        else {
          apply(set, area.items, [key, now]);
          area.length += key.length + now.length;
        }
      }
    }
    internals.stored(name, key, old, now, url);
    return;
  }
  if (change === true) {
    for (const name of names) {
      defineProperty(window, name, {
        configurable: true,
        enumerable: true,
        get() { throw new DOMException(`a document without an origin has no ${name}`, 'SecurityError'); },
      });
    }
    return;
  }
  names.forEach((name, i) => {
    let told = false;
    defineProperty(stores, name, {
      configurable: true,
      get() {
        if (!told) {
          told = true;
          tellHost('storage used', i);
        }
        if (made[name]) return made[name];
        const items = new Map();
        const area = made[name] = { name, items, length: 0 };
        fill(area, i);
        items.set = (k, v) => { tellHost('storage set', i, stringify(href), stringify(k), stringify(v)); return apply(set, items, [k, v]); };
        items.delete = (k) => { tellHost('storage delete', i, stringify(href), stringify(k)); return apply(remove, items, [k]); };
        items.clear = () => { tellHost('storage clear', i, stringify(href)); apply(clear, items, []); };
        return area;
      },
    });
  });
})
