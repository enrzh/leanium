// The part of the web API that is not worth crossing into native code for:
// events, observers, storage, location, console. Runs once per context, before
// any page script. `native` holds the functions of bindings.rs.
(function (native, window) {
  'use strict';
  const { apply, ownKeys } = Reflect;
  const { defineProperty, defineProperties, create, setPrototypeOf } = Object;
  const {
    EventTarget, Node, Document, DocumentFragment, CharacterData, Text, Comment,
    Element, HTMLElement, SVGElement, NodeList, HTMLCollection, DocumentType,
  } = window;
  const document = window.document;
  const [userAgent, language, href, innerWidth, innerHeight] = native.environment();

  const expose = (name, value) =>
    defineProperty(window, name, { value, writable: true, configurable: true, enumerable: false });
  const define = (target, members) => {
    for (const key of ownKeys(members)) {
      const d = Object.getOwnPropertyDescriptor(members, key);
      d.enumerable = typeof key === 'string';
      defineProperty(target, key, d);
    }
  };
  const tag = (cls, name = cls.name) =>
    defineProperty(cls.prototype, Symbol.toStringTag, { value: name, configurable: true });

  // ----- errors -----

  const codes = {
    IndexSizeError: 1, HierarchyRequestError: 3, WrongDocumentError: 4, InvalidCharacterError: 5,
    NotFoundError: 8, NotSupportedError: 9, InvalidStateError: 11, SyntaxError: 12,
    SecurityError: 18, NetworkError: 19, AbortError: 20, QuotaExceededError: 22, TimeoutError: 23,
  };
  class DOMException extends Error {
    constructor(message = '', name = 'Error') {
      super(message);
      // An own property, unlike in the standard, so that V8 shows it in
      // messages.
      defineProperty(this, 'name', { value: `${name}`, configurable: true });
    }
    get code() { return codes[this.name] ?? 0; }
  }
  expose('DOMException', DOMException);

  // ----- events -----

  let internals;
  class Event {
    #type; #bubbles; #cancelable; #composed;
    #target = null; #current = null; #phase = 0; #path = null;
    #prevented = false; #stop = false; #stopNow = false; #passive = false;
    #trusted = false; #time = native.now();
    constructor(type, init) {
      if (arguments.length === 0) throw new TypeError('1 argument required, but only 0 present');
      this.#type = `${type}`;
      this.#bubbles = !!init?.bubbles;
      this.#cancelable = !!init?.cancelable;
      this.#composed = !!init?.composed;
    }
    get type() { return this.#type; }
    get target() { return this.#target; }
    get srcElement() { return this.#target; }
    get currentTarget() { return this.#current; }
    get eventPhase() { return this.#phase; }
    get bubbles() { return this.#bubbles; }
    get cancelable() { return this.#cancelable; }
    get composed() { return this.#composed; }
    get defaultPrevented() { return this.#prevented; }
    get isTrusted() { return this.#trusted; }
    get timeStamp() { return this.#time; }
    get returnValue() { return !this.#prevented; }
    set returnValue(v) { if (!v) this.preventDefault(); }
    get cancelBubble() { return this.#stop; }
    set cancelBubble(v) { if (v) this.#stop = true; }
    preventDefault() { if (this.#cancelable && !this.#passive) this.#prevented = true; }
    stopPropagation() { this.#stop = true; }
    stopImmediatePropagation() { this.#stop = this.#stopNow = true; }
    composedPath() { return this.#path ? this.#path.slice() : []; }
    initEvent(type, bubbles = false, cancelable = false) {
      if (this.#phase) return;
      this.#type = `${type}`;
      this.#bubbles = !!bubbles;
      this.#cancelable = !!cancelable;
      this.#prevented = false;
    }
    static {
      internals = {
        is: (e) => typeof e === 'object' && e !== null && #type in e,
        busy: (e) => e.#phase !== 0,
        begin(e, target, path, trusted) {
          e.#target = target;
          e.#path = path;
          e.#trusted = trusted;
        },
        at(e, current, phase) { e.#current = current; e.#phase = phase; },
        passive(e, on) { e.#passive = on; },
        stopped: (e) => e.#stop,
        stoppedNow: (e) => e.#stopNow,
        end(e) {
          e.#current = e.#path = null;
          e.#phase = 0;
          e.#stop = e.#stopNow = false;
          return !e.#prevented;
        },
      };
    }
  }
  tag(Event);
  for (const [name, value] of [['NONE', 0], ['CAPTURING_PHASE', 1], ['AT_TARGET', 2], ['BUBBLING_PHASE', 3]]) {
    defineProperty(Event, name, { value, enumerable: true });
    defineProperty(Event.prototype, name, { value, enumerable: true });
  }
  class CustomEvent extends Event {
    #detail;
    constructor(type, init) {
      super(...arguments);
      this.#detail = init?.detail ?? null;
    }
    get detail() { return this.#detail; }
  }
  tag(CustomEvent);
  expose('Event', Event);
  expose('CustomEvent', CustomEvent);

  // Listener lists, by target and type. Entries live exactly as long as their
  // target, and cycles between a node and its listeners stay collectable.
  const registry = new WeakMap();

  const invoke = (event, target, type, capture) => {
    const list = registry.get(target)?.[type];
    if (list !== undefined) {
      // `list` is replaced, never changed, by add and remove.
      for (let i = 0; i < list.length; i++) {
        const l = list[i];
        if (l.removed || l.capture !== capture) continue;
        if (l.once) unlisten(target, type, l);
        internals.passive(event, l.passive);
        try {
          const cb = l.callback;
          if (typeof cb === 'function') apply(cb, target, [event]);
          else cb.handleEvent(event);
        } catch (e) {
          native.report(e);
        }
        internals.passive(event, false);
        if (internals.stoppedNow(event)) return;
      }
    }
    if (capture) return;
    const handler = target['on' + type];
    if (typeof handler === 'function') {
      try {
        if (apply(handler, target, [event]) === false) event.preventDefault();
      } catch (e) {
        native.report(e);
      }
    }
  };
  const unlisten = (target, type, l) => {
    l.removed = true;
    const lists = registry.get(target);
    const rest = lists[type].filter((x) => x !== l);
    if (rest.length) lists[type] = rest;
    else delete lists[type];
  };

  const dispatch = (target, event, trusted) => {
    const type = event.type;
    const nodes = native.eventPath(target);
    const path = nodes ?? [target];
    // The window sees every event of the document except `load`.
    if (nodes !== undefined && type !== 'load' && nodes[nodes.length - 1] === document) {
      nodes[nodes.length] = window;
    }
    internals.begin(event, target, path, trusted);
    for (let i = path.length - 1; i > 0 && !internals.stopped(event); i--) {
      internals.at(event, path[i], 1);
      invoke(event, path[i], type, true);
    }
    for (let i = 0; i < path.length && !internals.stopped(event); i++) {
      if (i > 0 && !event.bubbles) break;
      internals.at(event, path[i], i ? 3 : 2);
      if (i === 0) {
        invoke(event, target, type, true);
        if (internals.stoppedNow(event)) break;
      }
      invoke(event, path[i], type, false);
    }
    return internals.end(event);
  };

  define(EventTarget.prototype, {
    addEventListener(type, callback, options) {
      const target = this ?? window;
      type = `${type}`;
      if (callback === null || callback === undefined) return;
      if (typeof callback !== 'function' && typeof callback !== 'object') {
        throw new TypeError("parameter 2 is not of type 'Object'");
      }
      const o = typeof options === 'object' && options !== null ? options : { capture: !!options };
      const capture = !!o.capture;
      const signal = o.signal;
      if (signal?.aborted) return;
      let lists = registry.get(target);
      if (lists === undefined) registry.set(target, (lists = create(null)));
      const list = lists[type] ?? [];
      for (const l of list) if (l.callback === callback && l.capture === capture) return;
      const l = { callback, capture, once: !!o.once, passive: !!o.passive, removed: false };
      lists[type] = [...list, l];
      if (signal) {
        signal.addEventListener('abort', () => l.removed || unlisten(target, type, l), { once: true });
      }
    },
    removeEventListener(type, callback, options) {
      const target = this ?? window;
      type = `${type}`;
      const capture = typeof options === 'object' && options !== null ? !!options.capture : !!options;
      const l = registry.get(target)?.[type]
        ?.find((x) => x.callback === callback && x.capture === capture);
      if (l) unlisten(target, type, l);
    },
    dispatchEvent(event) {
      if (!internals.is(event)) throw new TypeError("parameter 1 is not of type 'Event'");
      if (internals.busy(event)) {
        throw new DOMException('the event is already being dispatched', 'InvalidStateError');
      }
      return dispatch(this ?? window, event, false);
    },
  });

  const signalKey = {};
  class AbortSignal extends EventTarget {
    #aborted = false; #reason;
    get aborted() { return this.#aborted; }
    get reason() { return this.#reason; }
    throwIfAborted() { if (this.#aborted) throw this.#reason; }
    constructor(key) {
      super();
      if (key !== signalKey) throw new TypeError('Illegal constructor');
    }
    static {
      internals.signal = () => new AbortSignal(signalKey);
      internals.abort = (s, reason) => {
        if (s.#aborted) return;
        s.#aborted = true;
        s.#reason = reason === undefined
          ? new DOMException('signal is aborted without reason', 'AbortError') : reason;
        dispatch(s, new Event('abort'), true);
      };
    }
  }
  class AbortController {
    #signal = internals.signal();
    get signal() { return this.#signal; }
    abort(reason) { internals.abort(this.#signal, reason); }
  }
  tag(AbortSignal);
  tag(AbortController);
  expose('AbortSignal', AbortSignal);
  expose('AbortController', AbortController);

  // ----- additions to the node interfaces -----

  for (const cls of [EventTarget, Node, Document, DocumentFragment, DocumentType, CharacterData,
    Text, Comment, Element, HTMLElement, SVGElement, NodeList, HTMLCollection]) tag(cls);

  const kinds = {
    ELEMENT_NODE: 1, ATTRIBUTE_NODE: 2, TEXT_NODE: 3, CDATA_SECTION_NODE: 4,
    PROCESSING_INSTRUCTION_NODE: 7, COMMENT_NODE: 8, DOCUMENT_NODE: 9,
    DOCUMENT_TYPE_NODE: 10, DOCUMENT_FRAGMENT_NODE: 11,
  };
  for (const target of [Node, Node.prototype]) {
    for (const name in kinds) defineProperty(target, name, { value: kinds[name], enumerable: true });
  }

  const A = Array.prototype;
  define(NodeList.prototype, {
    [Symbol.iterator]: A.values, values: A.values, keys: A.keys, entries: A.entries,
    forEach: A.forEach,
  });
  define(HTMLCollection.prototype, { [Symbol.iterator]: A.values });

  // Nodes and strings, as accepted by append() and friends, as one node.
  const gather = (items) => {
    const toNode = (x) => (x instanceof Node ? x : document.createTextNode(x));
    if (items.length === 1) return toNode(items[0]);
    const fragment = document.createDocumentFragment();
    for (const item of items) fragment.appendChild(toNode(item));
    return fragment;
  };
  const parentNode = {
    append(...items) { this.appendChild(gather(items)); },
    prepend(...items) { this.insertBefore(gather(items), this.firstChild); },
    replaceChildren(...items) {
      const node = gather(items);
      while (this.firstChild) this.removeChild(this.firstChild);
      this.appendChild(node);
    },
  };
  for (const cls of [Document, DocumentFragment, Element]) define(cls.prototype, parentNode);
  // The nearest sibling that is not itself among the inserted items.
  const viable = (node, step, items) => {
    do node = node[step]; while (node && items.includes(node));
    return node;
  };
  const childNode = {
    before(...items) {
      const parent = this.parentNode;
      if (!parent) return;
      const previous = viable(this, 'previousSibling', items);
      const node = gather(items);
      parent.insertBefore(node, previous ? previous.nextSibling : parent.firstChild);
    },
    after(...items) {
      const parent = this.parentNode;
      if (!parent) return;
      const next = viable(this, 'nextSibling', items);
      parent.insertBefore(gather(items), next);
    },
    replaceWith(...items) {
      const parent = this.parentNode;
      if (!parent) return;
      const next = viable(this, 'nextSibling', items);
      const node = gather(items);
      if (this.parentNode === parent) parent.replaceChild(node, this);
      else parent.insertBefore(node, next);
    },
  };
  for (const cls of [CharacterData, Element, DocumentType]) define(cls.prototype, childNode);

  const token = (t) => {
    t = `${t}`;
    if (t === '') throw new DOMException('the token must not be empty', 'SyntaxError');
    if (/[\t\n\f\r ]/.test(t)) {
      throw new DOMException('the token must not contain whitespace', 'InvalidCharacterError');
    }
    return t;
  };
  const only = {};
  const guard = (key) => {
    if (key !== only) throw new TypeError('Illegal constructor');
  };
  class DOMTokenList {
    #element;
    constructor(key, element) { guard(key); this.#element = element; }
    get value() { return this.#element.className; }
    set value(v) { this.#element.className = v; }
    #tokens() { return [...new Set(this.value.split(/[\t\n\f\r ]+/).filter(Boolean))]; }
    get length() { return this.#tokens().length; }
    item(i) { return this.#tokens()[i] ?? null; }
    contains(t) { return native.classToken(this.#element, `${t}`, 0); }
    add(...tokens) { for (const t of tokens.map(token)) native.classToken(this.#element, t, 1); }
    remove(...tokens) { for (const t of tokens.map(token)) native.classToken(this.#element, t, 2); }
    toggle(t, force) {
      t = token(t);
      const had = native.classToken(this.#element, t, 0);
      const want = force === undefined ? !had : !!force;
      if (want !== had) native.classToken(this.#element, t, want ? 1 : 2);
      return want;
    }
    replace(a, b) {
      a = token(a);
      b = token(b);
      const tokens = this.#tokens();
      const i = tokens.indexOf(a);
      if (i < 0) return false;
      tokens[i] = b;
      this.value = [...new Set(tokens)].join(' ');
      return true;
    }
    toString() { return this.value; }
    forEach(f, self) { this.#tokens().forEach((t, i) => apply(f, self, [t, i, this])); }
    [Symbol.iterator]() { return this.#tokens().values(); }
  }
  tag(DOMTokenList);
  expose('DOMTokenList', DOMTokenList);
  const tokenLists = new WeakMap();

  define(Element.prototype, {
    get classList() {
      let list = tokenLists.get(this);
      if (list === undefined) {
        list = new DOMTokenList(only, this);
        tokenLists.set(this, list);
      }
      return list;
    },
    set classList(v) { this.className = v; },
    toggleAttribute(name, force) {
      const had = this.hasAttribute(name);
      const want = force === undefined ? !had : !!force;
      if (want && !had) this.setAttribute(name, '');
      if (!want && had) this.removeAttribute(name);
      return want;
    },
  });

  // ----- window, location, navigator -----

  function Window() { throw new TypeError('Illegal constructor'); }
  Window.prototype = create(EventTarget.prototype, {
    constructor: { value: Window, configurable: true, writable: true },
  });
  tag(Window);
  setPrototypeOf(window, Window.prototype);
  expose('Window', Window);

  const url = /^([a-z][a-z0-9+.-]*:)(?:\/\/(?:[^/?#@]*@)?([^/?#]*))?([^?#]*)(\?[^#]*)?(#.*)?$/i.exec(href) ?? [];
  const host = (url[2] ?? '').toLowerCase();
  const port = /:(\d+)$/.exec(host)?.[1] ?? '';
  const parts = {
    href,
    protocol: (url[1] ?? 'about:').toLowerCase(),
    host,
    hostname: port ? host.slice(0, -port.length - 1) : host,
    port,
    pathname: url[3] || (host ? '/' : ''),
    search: url[4] === '?' ? '' : url[4] ?? '',
    hash: url[5] === '#' ? '' : url[5] ?? '',
  };
  parts.origin = /^https?:$/.test(parts.protocol) ? `${parts.protocol}//${host}` : 'null';
  class Location {
    constructor(key) { guard(key); }
    toString() { return href; }
    assign() { native.log(3, 'navigation from script is not supported yet'); }
    replace() { this.assign(); }
    reload() { this.assign(); }
  }
  for (const name in parts) {
    defineProperty(Location.prototype, name, {
      get: () => parts[name],
      set() { this.assign(); },
      enumerable: true,
      configurable: true,
    });
  }
  tag(Location);
  expose('Location', Location);
  const location = new Location(only);
  const fixedLocation = { get: () => location, set() { location.assign(); }, enumerable: true, configurable: true };
  defineProperty(window, 'location', fixedLocation);
  defineProperty(document, 'location', fixedLocation);

  class Navigator {
    constructor(key) { guard(key); }
    get userAgent() { return userAgent; }
    get appVersion() { return userAgent.replace(/^Mozilla\//, ''); }
    get appName() { return 'Netscape'; }
    get appCodeName() { return 'Mozilla'; }
    get product() { return 'Gecko'; }
    get platform() { return ''; }
    get vendor() { return ''; }
    get language() { return language; }
    get languages() { return Object.freeze([language]); }
    get onLine() { return true; }
    get cookieEnabled() { return false; }
    get hardwareConcurrency() { return 1; }
    get maxTouchPoints() { return 0; }
    javaEnabled() { return false; }
  }
  tag(Navigator);
  expose('Navigator', Navigator);

  const defaultView = { get: () => window, enumerable: true, configurable: true };
  defineProperty(Document.prototype, 'defaultView', defaultView);
  define(Document.prototype, {
    get cookie() { return ''; },
    set cookie(v) {},
    get referrer() { return ''; },
    get characterSet() { return 'UTF-8'; },
    get visibilityState() { return 'visible'; },
    get hidden() { return false; },
    get activeElement() { return this.body; },
    get currentScript() { return null; },
    hasFocus() { return true; },
    createEvent() { return new Event(''); },
  });

  const timeOrigin = Date.now();
  const performance = {
    now: () => native.now(),
    timeOrigin,
    mark() {},
    measure() {},
    getEntriesByName: () => [],
    getEntriesByType: () => [],
    toJSON: () => ({ timeOrigin }),
  };

  // ----- storage -----

  class Storage {
    #items = new Map();
    #bytes = 0;
    constructor(key) { guard(key); }
    get length() { return this.#items.size; }
    key(i) { return [...this.#items.keys()][i] ?? null; }
    getItem(k) { return this.#items.get(`${k}`) ?? null; }
    setItem(k, v) {
      k = `${k}`;
      v = `${v}`;
      const old = this.#items.get(k);
      const grown = this.#bytes + v.length + (old === undefined ? k.length : -old.length);
      if (grown > 5_000_000) throw new DOMException('the quota has been exceeded', 'QuotaExceededError');
      this.#bytes = grown;
      this.#items.set(k, v);
    }
    removeItem(k) {
      k = `${k}`;
      const old = this.#items.get(k);
      if (old === undefined) return;
      this.#bytes -= k.length + old.length;
      this.#items.delete(k);
    }
    clear() { this.#items.clear(); this.#bytes = 0; }
  }
  tag(Storage);
  expose('Storage', Storage);

  // ----- things that exist so that pages do not fail -----

  class MediaQueryList extends EventTarget {
    #media;
    constructor(key, media) { guard(key); super(); this.#media = media; }
    get media() { return this.#media; }
    get matches() { return false; }
    addListener(f) { this.addEventListener('change', f); }
    removeListener(f) { this.removeEventListener('change', f); }
  }
  tag(MediaQueryList);
  for (const name of ['MutationObserver', 'IntersectionObserver', 'ResizeObserver']) {
    const cls = {
      [name]: class {
        constructor(callback) {
          if (typeof callback !== 'function') throw new TypeError("parameter 1 is not of type 'Function'");
        }
        observe() {}
        unobserve() {}
        disconnect() {}
        takeRecords() { return []; }
      },
    }[name];
    tag(cls, name);
    expose(name, cls);
  }

  // Every property of a computed style reads as the empty string for now.
  const emptyStyle = new Proxy(Object.freeze({
    length: 0,
    getPropertyValue: () => '',
    getPropertyPriority: () => '',
    item: () => '',
  }), { get: (t, k) => (k in t ? t[k] : typeof k === 'string' ? '' : undefined) });

  // ----- fetch -----

  const pending = new Map();
  class Headers {
    #list = new Map();
    constructor(init) {
      if (!init) return;
      const pairs = typeof init[Symbol.iterator] === 'function' ? init : Object.entries(init);
      for (const [k, v] of pairs) this.append(k, v);
    }
    append(k, v) {
      k = `${k}`.toLowerCase();
      const old = this.#list.get(k);
      this.#list.set(k, old === undefined ? `${v}` : `${old}, ${v}`);
    }
    set(k, v) { this.#list.set(`${k}`.toLowerCase(), `${v}`); }
    get(k) { return this.#list.get(`${k}`.toLowerCase()) ?? null; }
    has(k) { return this.#list.has(`${k}`.toLowerCase()); }
    delete(k) { this.#list.delete(`${k}`.toLowerCase()); }
    forEach(f, self) { for (const [k, v] of this) apply(f, self, [v, k, this]); }
    entries() { return [...this.#list].sort((a, b) => (a[0] < b[0] ? -1 : 1)).values(); }
    [Symbol.iterator]() { return this.entries(); }
  }
  tag(Headers);
  expose('Headers', Headers);
  class Response {
    #status; #url; #headers; #body; #used = false;
    constructor(key, status, url, headers, body) {
      guard(key);
      this.#status = status;
      this.#url = url;
      this.#headers = headers;
      this.#body = body;
    }
    get status() { return this.#status; }
    get ok() { return this.#status >= 200 && this.#status < 300; }
    get url() { return this.#url; }
    get headers() { return this.#headers; }
    get bodyUsed() { return this.#used; }
    async text() {
      if (this.#used) throw new TypeError('body stream already read');
      this.#used = true;
      const body = this.#body;
      this.#body = '';
      return body;
    }
    async json() { return JSON.parse(await this.text()); }
  }
  tag(Response);
  expose('Response', Response);
  const fetch = (input, init) => new Promise((resolve, reject) => {
    const headers = [...new Headers(init?.headers)].flat();
    const body = init?.body;
    const id = native.fetch(`${input}`, `${init?.method ?? 'GET'}`.toUpperCase(), headers,
      body === undefined || body === null ? null : `${body}`);
    if (typeof id === 'string') reject(new TypeError(`Failed to fetch: ${id}`));
    else pending.set(id, { resolve, reject });
  });
  const fetchDone = (id, error, status, url, headers, body) => {
    const p = pending.get(id);
    if (p === undefined) return;
    pending.delete(id);
    if (error !== null) return p.reject(new TypeError(`Failed to fetch: ${error}`));
    const h = new Headers();
    for (let i = 0; i < headers.length; i += 2) h.append(headers[i], headers[i + 1]);
    p.resolve(new Response(only, status, url, h, body));
  };

  // ----- console -----

  const show = (v) => {
    if (typeof v === 'string') return v;
    if (typeof v === 'symbol' || typeof v === 'function') return String(v);
    if (typeof v !== 'object' || v === null) return `${v}`;
    try {
      if (v instanceof Error) return `${v.stack || v}`;
      if (v instanceof Node) return v instanceof Element ? v.cloneNode(false).outerHTML : v.nodeName;
      return JSON.stringify(v) ?? String(v);
    } catch {
      return Object.prototype.toString.call(v);
    }
  };
  const print = (level) => (...args) => native.log(level, args.map(show).join(' '));
  const console = {
    debug: print(0), log: print(1), info: print(2), warn: print(3), error: print(4),
    trace: print(0), dir: print(1), table: print(1), group: print(1), groupCollapsed: print(1),
    groupEnd() {}, time() {}, timeEnd() {}, timeLog() {}, count() {}, countReset() {}, clear() {},
    assert(ok, ...args) { if (!ok) native.log(4, `Assertion failed: ${args.map(show).join(' ')}`); },
  };

  // ----- installing on window -----

  define(window, {
    window, self: window, frames: window, parent: window, top: window, length: 0,
    navigator: new Navigator(only), performance, fetch,
    innerWidth, innerHeight, outerWidth: innerWidth, outerHeight: innerHeight,
    devicePixelRatio: 1, scrollX: 0, scrollY: 0, pageXOffset: 0, pageYOffset: 0,
    screen: { width: innerWidth, height: innerHeight, availWidth: innerWidth, availHeight: innerHeight, colorDepth: 24, pixelDepth: 24 },
    localStorage: new Storage(only), sessionStorage: new Storage(only),
    getComputedStyle: () => emptyStyle,
    matchMedia: (media) => new MediaQueryList(only, `${media}`),
    scrollTo() {}, scrollBy() {}, scroll() {}, alert(m) { native.log(2, `alert: ${m}`); },
    name: '',
  });
  expose('console', console);
  defineProperty(window, 'document', { value: document, enumerable: true });

  native.hooks(
    (name, message) => new DOMException(message, name),
    (target, type, bubbles, cancelable) => dispatch(target, new Event(type, { bubbles, cancelable }), true),
    fetchDone,
  );
})
