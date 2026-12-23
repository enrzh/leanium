// The windows of other documents, as script sees them. See `frames.rs`. Runs
// before any script of the page.
//
// Every frame has a script engine of its own, so what is here of another window
// is a stand-in that can do what is allowed across origins, for all frames.
// Messages to the browser are console messages that start with a secret; a
// question has one for the rectangle of an element behind it, and `x` of the
// answer is what was asked for. Windows go by number plus one, 0 is none.
// Most pages have no frames: what those need is made with the first use. What
// sees the secret is taken before the page can put something else in its place.
(function (secret, name, me, around, title) {
  'use strict';
  const window = globalThis;
  const { document, console, Object } = window;
  const { defineProperty, getOwnPropertyDescriptor: own } = Object;
  const { apply } = window.Reflect;
  const debug = console.debug;
  const rect = window.Element.prototype.getBoundingClientRect;
  const elements = apply(document.getElementsByTagName, document, ['iframe']);
  const ask = (text, node = document.documentElement) => {
    if (!node) return 0;
    debug(secret + text);
    return apply(rect, node, []).x;
  };

  // Those that a page may put something else in place of.
  const loose = (key, get) => defineProperty(window, key, {
    configurable: true,
    enumerable: true,
    get,
    set(value) { defineProperty(window, key, { value, writable: true, configurable: true, enumerable: true }); },
  });

  const makeAll = () => {
    const { Proxy, Map, URL, DOMException, MessageChannel, MessagePort, MessageEvent, JSON, String } = window;
    const { create, keys } = Object;
    const send = window.EventTarget.prototype.dispatchEvent;
    const escape = window.encodeURIComponent;
    const connected = own(window.Node.prototype, 'isConnected').get;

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
    const encode = (value, transfer, to) => {
      const list = [];
      const seen = new Map();
      const pairs = (o) => keys(o).flatMap((k) => [k, put(o[k])]);
      const describe = (o) => {
        if (o instanceof MessagePort) {
          if (!transfer.includes(o)) refuse('A MessagePort that is not transferred');
          return ['p', extend(o, to)];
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
    const decode = (text, from) => {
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
          case 'p': return keep(receive(a, from));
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

    // Ports go on through here: each side keeps one, and tells what it hears.
    const open = new Map();
    let count = 0;
    const relay = (port, key, to) => {
      open.set(key, port);
      port.onmessage = (e) => debug(`${secret}M${to} ${escape(key)} ${encode(e.data, [...e.ports], to)}`);
    };
    const extend = (port, to) => {
      const key = `${me}.${++count}`;
      relay(port, key, to);
      return key;
    };
    const receive = (key, from) => {
      const { port1, port2 } = new MessageChannel();
      relay(port2, key, from);
      return port1;
    };

    // ----- windows -----

    const lead = (id, url) => {
      debug(`${secret}L${id} ${escape(new URL(`${url}`, document.baseURI).href)}`);
    };
    const denied = (key) => {
      throw new DOMException(`'${String(key)}' of a window in another frame is out of reach.`, 'SecurityError');
    };
    const quiet = (key) => key === 'then' || typeof key === 'symbol';
    const refusing = {
      defineProperty: (_, key) => denied(key),
      deleteProperty: (_, key) => denied(key),
      getPrototypeOf: () => null,
      setPrototypeOf: () => false,
      preventExtensions: () => false,
    };
    const make = (id) => {
      const location = new Proxy(create(null), {
        ...refusing,
        get(_, key) {
          if (key === 'replace') return (url) => lead(id, url);
          return quiet(key) ? undefined : denied(key);
        },
        set(_, key, url) {
          if (key !== 'href') denied(key);
          lead(id, url);
          return true;
        },
      });
      const methods = {
        __proto__: null,
        postMessage(data, options, transfer) {
          if (arguments.length === 0) throw new window.TypeError('1 argument required, but only 0 present');
          const full = typeof options === 'object' && options !== null;
          let target = full ? options.targetOrigin : options;
          target = target === undefined ? '/' : `${target}`;
          if (target !== '*' && target !== '/') {
            try {
              target = new URL(target).origin;
            } catch {
              throw new DOMException(`Invalid target origin '${target}'`, 'SyntaxError');
            }
          }
          const text = encode(data, [...((full ? options.transfer : transfer) ?? [])], id);
          debug(`${secret}P${id} ${escape(target)} ${text}`);
        },
        focus() {}, blur() {}, close() {},
      };
      const proxy = new Proxy(create(null), {
        ...refusing,
        get(_, key) {
          switch (key) {
            case 'window': case 'self': case 'frames': return proxy;
            case 'parent': return at(ask(`p${id}`)) ?? null;
            case 'top': return at(1);
            case 'length': return ask(`n${id}`);
            case 'closed': return ask(`x${id}`) === 0;
            case 'opener': return null;
            case 'location': return location;
          }
          if (key in methods) return methods[key];
          if (quiet(key)) return undefined;
          if (/^\d+$/.test(key)) return at(ask(`i${id} ${key}`));
          return at(ask(`k${id} ${escape(key)}`)) ?? denied(key);
        },
        set(_, key, value) {
          if (key !== 'location') denied(key);
          lead(id, value);
          return true;
        },
        has: (_, key) => !quiet(key) && ask(`k${id} ${escape(key)}`) !== 0,
        getOwnPropertyDescriptor: () => undefined,
        ownKeys: () => [],
      });
      return proxy;
    };
    const windows = new Map([[me, window]]);
    const at = (number) => {
      if (!number) return undefined;
      const id = number - 1;
      if (!windows.has(id)) windows.set(id, make(id));
      return windows.get(id);
    };
    const inside = (frame) => (frame && apply(connected, frame, []) ? at(ask('e', frame)) ?? null : null);

    const named = new window.Set();
    let numbered = 0;
    const sync = () => {
      for (; numbered < elements.length; numbered++) {
        const i = numbered;
        defineProperty(window, i, { configurable: true, get: () => inside(elements[i]) ?? undefined });
      }
      for (const frame of elements) {
        const key = frame.name;
        if (key && !named.has(key) && !own(window, key)) {
          named.add(key);
          loose(key, () => inside([...elements].find((f) => f.name === key)) ?? undefined);
        }
      }
    };

    return {
      at,
      inside,
      sync,
      deliver(from, origin, text) {
        const { data, ports } = decode(text, from);
        apply(send, window, [new MessageEvent('message', { data, origin, source: at(from + 1) ?? null, ports })]);
      },
      port(from, key, text) {
        const { data, ports } = decode(text, from);
        open.get(key)?.postMessage(data, ports);
      },
      // `window.open` with the name of a window that is there.
      open(target, url) {
        const key = `${target}`;
        const to = /^_top$/i.test(key) ? at(1)
          : /^_parent$/i.test(key) ? at(around + 1)
          : key && key[0] !== '_' ? inside([...elements].find((f) => f.name === key)) : null;
        if (!to || to === window) return null;
        if (url !== '') to.location = url;
        return to;
      },
    };
  };
  let made;
  const all = () => (made ??= makeAll());

  loose('frames', () => { if (elements.length) all().sync(); return window; });
  loose('length', () => elements.length);
  if (me !== 0) {
    loose('parent', () => all().at(around + 1));
    defineProperty(window, 'top', { configurable: true, enumerable: true, get: () => all().at(1) });
    window.name = title;
  }
  const frame = window.HTMLIFrameElement.prototype;
  defineProperty(frame, 'contentWindow', {
    configurable: true,
    enumerable: true,
    get() { return all().inside(this); },
  });

  // Loads the document again, also if the URL is the same.
  const src = own(frame, 'src');
  defineProperty(frame, 'src', {
    ...src,
    set(value) {
      const old = this.getAttribute('src');
      apply(src.set, this, [value]);
      if (this.getAttribute('src') === old) ask('s', this);
    },
  });

  // What the browser calls.
  defineProperty(window, name, {
    value: Object.freeze({
      sync: () => all().sync(),
      deliver: (...args) => all().deliver(...args),
      port: (...args) => all().port(...args),
      open: (target, url) => (elements.length || me !== 0 || target[0] === '_' ? all().open(target, url) : null),
    }),
  });
})
