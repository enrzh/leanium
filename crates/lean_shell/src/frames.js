// Stands in for the script of a document that another engine has. See
// `frames/windows.rs`. Runs in an empty document that the engine has in its
// place, and nowhere else.
//
// What arrives here goes there as text, in console messages that start with a
// secret; what comes from there is sent on from here, so that it has the right
// `source` and `origin`. `mark` begins the names of ports; no other stand-in
// has it.
(function (secret, name, mark) {
  'use strict';
  const window = globalThis;
  const { console, Object, Map, DOMException, MessageChannel, MessagePort, JSON, String } = window;
  const { defineProperty, keys } = Object;
  const { apply } = window.Reflect;
  const debug = console.debug;
  const escape = window.encodeURIComponent;

  // ----- values on their way -----

  // Primitives stand for themselves, `[i]` for the object at `i` of the list,
  // and `[kind, text]` for what JSON does not know.
  const { ArrayBuffer, Uint8Array, Date, RegExp, Set, Error, Array, BigInt, Number, Boolean } = window;
  const { btoa, atob } = window;
  const errors = ['EvalError', 'RangeError', 'ReferenceError', 'SyntaxError', 'TypeError', 'URIError'];
  const refuse = (what) => { throw new DOMException(`${what} could not be cloned.`, 'DataCloneError'); };
  const pack = (buffer) => {
    const bytes = new Uint8Array(buffer);
    let text = '';
    for (let i = 0; i < bytes.length; i += 8192) text += apply(String.fromCharCode, null, bytes.subarray(i, i + 8192));
    return btoa(text);
  };
  const unpack = (text) => Uint8Array.from(atob(text), (c) => c.charCodeAt(0)).buffer;
  const encode = (value, transfer) => {
    const list = [];
    const seen = new Map();
    const pairs = (o) => keys(o).flatMap((k) => [k, put(o[k])]);
    const describe = (o) => {
      if (o instanceof MessagePort) {
        if (!transfer.includes(o)) refuse('A MessagePort that is not transferred');
        return ['p', extend(o)];
      }
      if (Array.isArray(o)) return ['a', o.length, pairs(o)];
      if (o instanceof Date) return ['d', o.getTime()];
      if (o instanceof RegExp) return ['r', o.source, o.flags];
      if (o instanceof Map) return ['m', [...o].flatMap(([k, v]) => [put(k), put(v)])];
      if (o instanceof Set) return ['s', [...o].map(put)];
      if (o instanceof ArrayBuffer) return ['b', pack(o)];
      if (ArrayBuffer.isView(o)) {
        return ['v', o.constructor.name, pack(o.buffer.slice(o.byteOffset, o.byteOffset + o.byteLength))];
      }
      if (o instanceof Error) return ['e', errors.includes(o.name) ? o.name : 'Error', `${o.message}`, `${o.stack}`];
      if (o instanceof String || o instanceof Number || o instanceof Boolean) return ['w', put(o.valueOf())];
      if (o instanceof window.EventTarget || o instanceof window.Blob || o instanceof window.Event) refuse('The object');
      return ['o', pairs(o)];
    };
    const put = (v) => {
      switch (typeof v) {
        case 'string': case 'boolean': return v;
        case 'number': return Number.isFinite(v) && !Object.is(v, -0) ? v : ['n', Object.is(v, -0) ? '-0' : `${v}`];
        case 'undefined': return ['u', ''];
        case 'bigint': return ['i', `${v}`];
        case 'object': break;
        default: refuse(typeof v === 'symbol' ? 'A symbol' : 'A function');
      }
      if (v === null) return null;
      let i = seen.get(v);
      if (i === undefined) {
        i = list.push(null) - 1;
        seen.set(v, i);
        list[i] = describe(v);
      }
      return [i];
    };
    const root = put(value);
    const ports = transfer.filter((t) => t instanceof MessagePort).map(put);
    return JSON.stringify([root, list, ports]);
  };
  const decode = (text) => {
    const [root, list, ports] = JSON.parse(text);
    const made = [];
    const fill = (o, pairs) => {
      for (let i = 0; i < pairs.length; i += 2) {
        defineProperty(o, pairs[i], { value: get(pairs[i + 1]), writable: true, enumerable: true, configurable: true });
      }
      return o;
    };
    const build = (i) => {
      const [kind, a, b, c] = list[i];
      const keep = (o) => (made[i] = o);
      switch (kind) {
        case 'p': return keep(receive(a));
        case 'a': return fill(keep(new Array(a)), b);
        case 'd': return keep(new Date(a ?? NaN));
        case 'r': return keep(new RegExp(a, b));
        case 'b': return keep(unpack(a));
        case 'v': return keep(new window[a](unpack(b)));
        case 'w': return keep(Object(get(a)));
        case 'm': {
          const m = keep(new Map());
          for (let j = 0; j < a.length; j += 2) m.set(get(a[j]), get(a[j + 1]));
          return m;
        }
        case 's': {
          const s = keep(new Set());
          for (const v of a) s.add(get(v));
          return s;
        }
        case 'e': {
          const e = keep(new window[a](b));
          defineProperty(e, 'stack', { value: c, writable: true, configurable: true });
          return e;
        }
        default: return fill(keep({}), a);
      }
    };
    const get = (v) => {
      if (!Array.isArray(v)) return v;
      switch (v[0]) {
        case 'n': return Number(v[1]);
        case 'u': return undefined;
        case 'i': return BigInt(v[1]);
        default: return v[0] in made ? made[v[0]] : build(v[0]);
      }
    };
    return { data: get(root), ports: ports.map(get) };
  };

  // Where a window is, as indices from the page on.
  const place = (w) => {
    const path = [];
    for (let i; w && w !== w.parent; w = w.parent) {
      for (i = 0; i < w.parent.length && w.parent[i] !== w;) i++;
      path.unshift(i);
    }
    return path.join('.');
  };

  // Ports go on through here: each side keeps one, and tells what it hears.
  const open = new Map();
  let count = 0;
  const relay = (port, key) => {
    open.set(key, port);
    port.onmessage = (e) => debug(`${secret}|M${escape(key)} ${encode(e.data, [...e.ports])}`);
  };
  const extend = (port) => {
    const key = `${mark}.${++count}`;
    relay(port, key);
    return key;
  };
  const receive = (key) => {
    const { port1, port2 } = new MessageChannel();
    relay(port2, key);
    return port1;
  };

  window.addEventListener('message', (e) => {
    debug(`${secret}${place(e.source)}|P${escape(e.origin)} ${encode(e.data, [...e.ports])}`);
  });
  defineProperty(window, name, {
    value: Object.freeze({
      // `path` leads from the page to a window.
      deliver(path, text) {
        const { data, ports } = decode(text);
        path.reduce((w, i) => w[i], window.top).postMessage(data, '*', ports);
      },
      port(key, text) {
        const { data, ports } = decode(text);
        open.get(key)?.postMessage(data, ports);
      },
    }),
  });
})
