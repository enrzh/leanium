// Connects a page to the browser around it: clicks made by script, the
// selection in controls, navigation, history and forms. Runs before any script
// of the page.
//
// Messages to the browser are console messages that start with a secret, and a
// node travels as a question about its rectangle (`tell`). What the bridge
// offers is nothing a page could not do to itself.
(function (name, secret, probe) {
  'use strict';
  const window = globalThis;
  const { document, console, history, location, URL } = window;
  const { defineProperty, getOwnPropertyDescriptor: own } = Object;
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
      post('select', start, end);
      tell(this);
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
  const L = window.Location.prototype;
  const { assign: lead, replace: leadAndReplace } = L;
  const media = window.matchMedia;
  const { get: matches } = own(window.MediaQueryList.prototype, 'matches');
  // Whether the script that calls may lead this window: the functions here can
  // be called by other documents, and only the engine knows whose script it is.
  // It asks the host, as for a real URL, or throws if a sandbox forbids it.
  const may = () => {
    apply(lead, location, ['leanium-ask:']);
    return apply(matches, media(secret), []);
  };
  const go = (to, replace) => {
    let url;
    const text = `${to}`;
    try { url = new URL(text, document.baseURI).href; } catch { fail(`'${text}' is not a valid URL`, 'SyntaxError'); }
    const here = location.href;
    if (url.includes('#') && url.split('#')[0] === here.split('#')[0]) {
      if (!may()) return;
      if (url !== here) later(moved(url, !replace));
      post('hash', url, replace || url === here ? 1 : 0, current);
    } else if (url.startsWith('javascript:')) {
      if (may()) post('go', url, replace ? 1 : 0);
    } else {
      // A reference is relative to the document that calls.
      apply(replace ? leadAndReplace : lead, location, [text]);
    }
  };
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
  const travel = (by) => {
    let ok = false;
    // Whoever may not, is not told.
    try { ok = may(); } catch {}
    if (ok) post('travel', by);
  };
  method(H, 'back', () => travel(-1));
  method(H, 'forward', () => travel(1));
  method(H, 'go', (n = 0) => (n | 0 ? travel(n | 0) : post('reload')));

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

  // ----- viewport, visibility -----

  let visible = true;
  const D = window.Document.prototype;
  getter(D, 'visibilityState', () => (visible ? 'visible' : 'hidden'));
  getter(D, 'hidden', () => !visible);
  let lists = [];
  method(window, 'matchMedia', (query) => {
    const list = media(query);
    lists.push({ list: new WeakRef(list), matches: list.matches });
    return list;
  });

  // ----- what the browser calls -----

  const api = {
    submit() {
      const [form, by] = take();
      form?.requestSubmit(by ?? null);
    },
    reset() { take()[0]?.reset(); },
    caret(start, end) {
      const e = take()[0];
      if (e) apply(range, e, [start, end]);
    },
    fire(type) { apply(send, window, [new window.Event(type)]); },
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
