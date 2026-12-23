// Connects a page to the browser around it. `lean_js` has no hooks for typed
// input events, navigation, history, scrolling and form submission yet; this
// adds them from the outside, before any script of the page runs.
//
// Messages to the browser are console messages that start with a secret, and a
// node travels as a question about its rectangle (`tell`). What the bridge
// offers is nothing a page could not do to itself.
(function (name, secret, probe) {
  'use strict';
  const window = globalThis;
  const { document, console, history, location, URL } = window;
  const { defineProperty, setPrototypeOf, getOwnPropertyDescriptor: own, keys } = Object;
  const { apply } = Reflect;
  const debug = console.debug;
  const encode = window.encodeURIComponent;
  const rect = window.Element.prototype.getBoundingClientRect;
  const post = (...parts) => {
    let text = secret;
    for (let i = 0; i < parts.length; i++) {
      // Lone surrogates cannot be encoded.
      try { text += (i ? ' ' : '') + encode(parts[i]); } catch { text += ' '; }
    }
    debug(text);
  };
  const tell = (node) => { if (node) apply(rect, node, []); };
  const method = (target, key, value) =>
    defineProperty(target, key, { value, writable: true, configurable: true, enumerable: true });
  const getter = (target, key, get, set) =>
    defineProperty(target, key, { get, set, configurable: true, enumerable: true });

  // ----- events -----

  const targets = window.EventTarget.prototype;
  const listen = targets.addEventListener;
  const send = targets.dispatchEvent;
  const known = new Set();
  let wheel = false;
  const note = (type) => {
    if (!known.has(type)) {
      known.add(type);
      post('listen', type);
    }
  };
  const root = (t) => t === window || t === document || t === document.body || t === document.documentElement;
  method(targets, 'addEventListener', function addEventListener(type, callback, options) {
    apply(listen, this ?? window, [type, callback, options]);
    if (!callback) return;
    note(`${type}`);
    if (!wheel && /^(wheel|mousewheel)$/.test(type)) {
      const passive = typeof options === 'object' ? options?.passive : undefined;
      // Listeners on the page itself are passive unless they say otherwise.
      if (passive === false || (passive === undefined && !root(this ?? window))) {
        wheel = true;
        post('wheel');
      }
    }
  });
  for (const type of ['mousemove', 'mouseover', 'mouseout', 'mouseenter', 'mouseleave', 'pointermove',
    'pointerover', 'pointerout', 'pointerenter', 'pointerleave', 'scroll', 'wheel', 'keydown', 'keypress', 'keyup']) {
    for (const target of [window, window.Document.prototype, window.HTMLElement.prototype, window.SVGElement.prototype]) {
      const d = own(target, 'on' + type);
      if (d?.set) {
        getter(target, 'on' + type, d.get, function set(v) {
          note(type);
          if (type === 'wheel' && v && !wheel && !root(this)) { wheel = true; post('wheel'); }
          apply(d.set, this, [v]);
        });
      }
    }
  }

  // Nodes the browser pointed at, for the next call.
  let slots = [];
  const take = () => {
    const taken = slots;
    slots = [];
    return taken;
  };
  // Closed shadow roots by host: from outside no path leads into them.
  const closed = new WeakMap();
  const path = window.Event.prototype.composedPath;
  const pointed = (e) => {
    const node = apply(path, e, [])[0];
    if (e.currentTarget === window) slots.push(node);
    else slots[slots.length - 1] = node;
    if (!closed.has(node)) e.stopImmediatePropagation();
  };
  apply(listen, window, [probe, pointed, true]);
  const attach = window.Element.prototype.attachShadow;
  method(window.Element.prototype, 'attachShadow', function attachShadow(init) {
    const root = apply(attach, this, [init]);
    if (root.mode === 'closed') {
      closed.set(this, root);
      apply(listen, root, [probe, pointed, true]);
    }
    return root;
  });
  // What a listener at `current` may see of a node: it, or the host around it.
  const rootOf = window.Node.prototype.getRootNode;
  const seenFrom = (node, current) => {
    const isShadow = (r) => r instanceof window.ShadowRoot;
    let root = apply(rootOf, node, []);
    if (!isShadow(root)) return node;
    const roots = [document];
    let at = current instanceof window.Node ? apply(rootOf, current, []) : document;
    for (; isShadow(at); at = apply(rootOf, at.host, [])) roots.push(at);
    for (; isShadow(root) && !roots.includes(root); root = apply(rootOf, node, [])) node = root.host;
    return node;
  };
  // The browser can only dispatch plain events. The first listener of all turns
  // one into the event it stands for.
  let next = null;
  const dress = (e) => {
    if (next === null || !e.isTrusted || e.type !== next.type) return;
    const { kind, fields } = next;
    next = null;
    setPrototypeOf(e, window[kind].prototype);
    for (const key of keys(fields)) defineProperty(e, key, { value: fields[key], enumerable: true, configurable: true });
    const other = fields.relatedTarget;
    if (other) defineProperty(e, 'relatedTarget', { get() { return seenFrom(other, this.currentTarget); } });
  };
  for (const type of ('pointerover pointerout pointerenter pointerleave pointermove pointerdown pointerup '
    + 'mouseover mouseout mouseenter mouseleave mousemove mousedown mouseup click dblclick auxclick contextmenu '
    + 'wheel keydown keypress keyup beforeinput input copy cut paste toggle').split(' ')) {
    apply(listen, window, [type, dress, true]);
  }
  // The element with the focus, also in shadow trees.
  const inside = (e) => {
    for (let next = e; next; next = (closed.get(e) ?? e.shadowRoot)?.activeElement) e = next;
    return e;
  };
  let focused = null;
  const focus = (e) => { focused = e; post('focus'); tell(e); };
  apply(listen, window, ['focus', (e) => {
    if (e.isTrusted && e.target !== window && e.target !== document) focus(inside(e.target));
  }, true]);
  apply(listen, window, ['blur', (e) => {
    if (e.isTrusted && e.target !== window && e.target !== document) { focused = null; post('blur'); }
  }, true]);
  // If the focus moves within a shadow tree, nobody outside gets the event.
  for (const type of ['HTMLElement', 'SVGElement']) {
    const p = window[type].prototype;
    const old = p.focus;
    method(p, 'focus', function (options) {
      apply(old, this, [options]);
      const now = inside(document.activeElement);
      if (now && now !== focused && now !== document.body) focus(now);
    });
  }

  // Clicks made by script follow links and submit forms too.
  const activate = (element) => { post('activate'); tell(element); };
  method(targets, 'dispatchEvent', function dispatchEvent(event) {
    const go = apply(send, this ?? window, [event]);
    if (go && event.type === 'click' && this instanceof window.Element) activate(this);
    return go;
  });
  const click = window.HTMLElement.prototype.click;
  method(window.HTMLElement.prototype, 'click', function () {
    if (this.disabled) return;
    if (this.localName === 'input' && /^(checkbox|radio)$/.test(this.type)) return void apply(click, this, []);
    const event = new window.PointerEvent('click', { bubbles: true, cancelable: true, composed: true, view: window });
    if (apply(send, this, [event])) activate(this);
  });

  // ----- text selection in controls -----

  let range;
  for (const type of ['HTMLInputElement', 'HTMLTextAreaElement']) {
    const p = window[type].prototype;
    range = p.setSelectionRange;
    method(p, 'setSelectionRange', function setSelectionRange(start, end, direction = 'none') {
      const max = this.value.length;
      end = Math.min(end >>> 0, max);
      start = Math.min(start >>> 0, end);
      apply(range, this, [start, end, direction]);
      if (inside(document.activeElement) === this) post('select', start, end);
    });
    method(p, 'select', function select() { this.setSelectionRange(0, this.value.length); });
    method(p, 'setRangeText', function setRangeText(text, start = this.selectionStart, end = this.selectionEnd) {
      const old = this.value;
      this.value = old.slice(0, start) + text + old.slice(end);
      this.setSelectionRange(start + text.length, start + text.length);
    });
  }

  // ----- navigation -----

  const fail = (message, kind) => { throw new window.DOMException(message, kind); };
  const go = (to, replace) => {
    let url;
    try { url = new URL(`${to}`, document.baseURI).href; } catch { fail(`'${to}' is not a valid URL`, 'SyntaxError'); }
    const here = location.href;
    if (url.includes('#') && url.split('#')[0] === here.split('#')[0]) {
      if (url !== here) later(moved(url, !replace));
      post('hash', url, replace || url === here ? 1 : 0, current);
    } else {
      post('go', url, replace ? 1 : 0);
    }
  };
  const L = window.Location.prototype;
  method(L, 'assign', function (to) { go(to, false); });
  method(L, 'replace', function (to) { go(to, true); });
  method(L, 'reload', function () { post('reload'); });
  for (const key of ['href', 'protocol', 'host', 'hostname', 'port', 'pathname', 'search', 'hash']) {
    const d = own(L, key);
    getter(L, key, d.get, (value) => {
      if (key === 'href') return go(value, false);
      const url = new URL(location.href);
      url[key] = value;
      go(url.href, false);
    });
  }
  for (const target of [window, document]) getter(target, 'location', () => location, (v) => go(v, false));

  const H = window.History.prototype;
  const { pushState, replaceState } = H;
  // States of the entries of this document, by the number the browser keeps.
  const states = new Map([[0, null]]);
  let current = 0;
  let last = 0;
  const later = window.setTimeout;
  // Moves to a fragment of this document. Returns what fires the events.
  const moved = (url, push) => {
    const old = location.href;
    if (push) { states.set(++last, null); current = last; }
    apply(replaceState, history, [states.get(current) ?? null, '', url]);
    return () => {
      apply(send, window, [new window.PopStateEvent('popstate', { state: history.state })]);
      apply(send, window, [new window.HashChangeEvent('hashchange', { oldURL: old, newURL: url })]);
    };
  };
  method(H, 'pushState', function (state, title, url) {
    apply(pushState, history, [state, title, url]);
    states.set(++last, state);
    current = last;
    post('push', location.href, current);
  });
  method(H, 'replaceState', function (state, title, url) {
    apply(replaceState, history, [state, title, url]);
    states.set(current, state);
    post('replace', location.href, current);
  });
  method(H, 'back', () => post('travel', -1));
  method(H, 'forward', () => post('travel', 1));
  method(H, 'go', (n = 0) => (n | 0 ? post('travel', n | 0) : post('reload')));
  method(window, 'open', (url = '', target = '') => {
    if (/^_(self|top|parent)$/i.test(target)) go(url, false);
    else if (url !== '') post('open', new URL(`${url}`, document.baseURI).href);
    return null;
  });

  // ----- forms -----

  const F = window.HTMLFormElement.prototype;
  const request = F.requestSubmit;
  let submitter = null;
  method(F, 'submit', function submit() {
    post('submit', submitter ? 1 : 0);
    tell(this);
    tell(submitter);
  });
  method(F, 'requestSubmit', function requestSubmit(by = null) {
    submitter = by;
    try { apply(request, this, [by]); } finally { submitter = null; }
  });
  method(F, 'reset', function reset() {
    if (apply(send, this, [new window.Event('reset', { bubbles: true, cancelable: true })])) {
      post('reset');
      tell(this);
    }
  });

  // ----- viewport, scrolling, visibility -----

  let maxX = 0;
  let maxY = 0;
  let visible = true;
  const place = (x, y) => {
    window.scrollX = window.pageXOffset = x;
    window.scrollY = window.pageYOffset = y;
  };
  const number = (v) => (Number.isFinite(v = Number(v)) ? v : 0);
  const scrollTo = (x, y) => {
    x = Math.max(0, Math.min(number(x), maxX));
    y = Math.max(0, Math.min(number(y), maxY));
    if (x === window.scrollX && y === window.scrollY) return;
    place(x, y);
    post('scroll', x, y);
  };
  const scroller = (relative) => function (x, y) {
    if (typeof x === 'object' && x !== null) ({ left: x, top: y } = x);
    if (relative) scrollTo(window.scrollX + number(x), window.scrollY + number(y));
    else scrollTo(x === undefined ? window.scrollX : x, y === undefined ? window.scrollY : y);
  };
  method(window, 'scrollTo', scroller(false));
  method(window, 'scroll', scroller(false));
  method(window, 'scrollBy', scroller(true));
  const E = window.Element.prototype;
  const isRoot = (e) => e === document.documentElement;
  // Offset and size of the content of an element that scrolls, as x, y, width
  // and height; all zero for others. With arguments it is scrolled there.
  const measure = (element, ...to) => {
    if (to.length) post('scrollbox', number(to[0]), number(to[1]));
    else post('measure');
    return apply(rect, element, []);
  };
  getter(E, 'scrollTop', function () { return isRoot(this) ? window.scrollY : measure(this).y; },
    function (v) { if (isRoot(this)) scrollTo(window.scrollX, v); else measure(this, measure(this).x, v); });
  getter(E, 'scrollLeft', function () { return isRoot(this) ? window.scrollX : measure(this).x; },
    function (v) { if (isRoot(this)) scrollTo(v, window.scrollY); else measure(this, v, measure(this).y); });
  for (const key of ['scrollTo', 'scroll', 'scrollBy']) {
    method(E, key, function (x, y) {
      if (isRoot(this)) return window[key](x, y);
      if (typeof x === 'object' && x !== null) ({ left: x, top: y } = x);
      const now = measure(this);
      if (key === 'scrollBy') measure(this, now.x + number(x ?? 0), now.y + number(y ?? 0));
      else measure(this, x ?? now.x, y ?? now.y);
    });
  }
  for (const [key, size] of [['scrollWidth', 'width'], ['scrollHeight', 'height']]) {
    const d = own(E, key);
    getter(E, key, function () {
      return (isRoot(this) ? 0 : Math.round(measure(this)[size])) || (d?.get ? apply(d.get, this, []) : 0);
    });
  }
  method(E, 'scrollIntoView', function scrollIntoView(how) {
    const block = how === false ? 'end' : how?.block ?? 'start';
    post('show', block);
    tell(this);
  });
  for (const [key, size] of [['clientWidth', 'innerWidth'], ['clientHeight', 'innerHeight']]) {
    const d = own(E, key);
    getter(E, key, function () { return isRoot(this) ? window[size] : apply(d.get, this, []); });
  }
  const D = window.Document.prototype;
  getter(D, 'visibilityState', () => (visible ? 'visible' : 'hidden'));
  getter(D, 'hidden', () => !visible);
  const media = window.matchMedia;
  let lists = [];
  method(window, 'matchMedia', (query) => {
    const list = media(query);
    lists.push({ list: new WeakRef(list), matches: list.matches });
    return list;
  });

  // ----- what the browser calls -----

  const editable = () => {
    const e = inside(document.activeElement);
    return e && /^(input|textarea)$/.test(e.localName) ? e : null;
  };
  const api = {
    // The next trusted event of `type` becomes a `kind`.
    next(type, kind, fields, related) {
      const nodes = take();
      if (related) fields[related] = nodes[0] ?? null;
      if (kind !== 'ToggleEvent' && kind !== 'ClipboardEvent') fields.view = window;
      if (kind === 'ClipboardEvent') {
        const text = fields.clipboardData ?? '';
        fields.clipboardData = {
          types: ['text/plain'], items: [], files: [],
          getData: (type) => (/^text(\/plain)?$/i.test(type) ? text : ''),
          setData(type, data) { if (/^text(\/plain)?$/i.test(type)) post('clipboard', data); },
        };
      }
      next = { type, kind, fields };
    },
    focus() { take()[0]?.focus(); },
    blur() { inside(document.activeElement)?.blur?.(); },
    submit() {
      const [form, by] = take();
      form?.requestSubmit(by ?? null);
    },
    reset() { take()[0]?.reset(); },
    caret(start, end) {
      const e = editable();
      if (e) apply(range, e, [start, end]);
    },
    fire(type) { apply(send, window, [new window.Event(type)]); },
    scrolled(x, y, toX, toY) {
      maxX = toX;
      maxY = toY;
      place(x, y);
    },
    resized(width, height, ratio) {
      Object.assign(window, { innerWidth: width, innerHeight: height, outerWidth: width, outerHeight: height,
        devicePixelRatio: ratio });
      Object.assign(window.visualViewport ?? {}, { width, height });
      api.fire('resize');
      lists = lists.filter((l) => {
        const list = l.list.deref();
        if (list && list.matches !== l.matches) {
          l.matches = list.matches;
          apply(send, list, [new window.MediaQueryListEvent('change', { media: list.media, matches: l.matches })]);
        }
        return !!list;
      });
    },
    seen(on) { visible = on; },
    leave() {
      const event = new window.Event('pagehide');
      defineProperty(event, 'persisted', { value: false });
      apply(send, window, [event]);
      if (visible) {
        visible = false;
        apply(send, document, [new window.Event('visibilitychange', { bubbles: true })]);
      }
      api.fire('unload');
    },
    travel(url, entry, hash) {
      const old = location.href;
      const state = states.get(entry) ?? null;
      apply(replaceState, history, [state, '', url]);
      current = entry;
      apply(send, window, [new window.PopStateEvent('popstate', { state })]);
      if (hash) apply(send, window, [new window.HashChangeEvent('hashchange', { oldURL: old, newURL: url })]);
    },
    hash(url, push) {
      if (location.href !== url) moved(url, push)();
      return current;
    },
  };
  defineProperty(window, name, { value: Object.freeze(api) });
})
