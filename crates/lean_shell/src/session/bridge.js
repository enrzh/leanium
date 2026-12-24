// Connects a page to the browser around it: clicks made by script, the
// selection in controls, navigation, history and forms. Runs before any script
// of the page.
//
// What the browser has to know goes through `tellHost`, which no page sees (see
// `LiveHost::told`). What the bridge offers is nothing a page could not do to
// itself.
//
// A page can replace every method and every constructor, also for the other
// documents of its origin. So what is used after the start is taken here, and
// what decides something does without methods of arrays, strings and regular
// expressions, and without `[a, b] = list`. `begins`, `beforeHash`, `includes`,
// `href`, `steps`, `enter`, `moveTo`, `navigate`, `dispatch`, `internals`, `rare` and
// `native` are those of the prelude, and so are `Map` and `WeakMap`, which have
// methods of their own.
(function (name, probe) {
  'use strict';
  const window = globalThis;
  const {
    document, location, Event, PointerEvent, PopStateEvent, HashChangeEvent, MediaQueryListEvent,
    DOMException, WeakRef,
  } = window;
  const { defineProperty, getOwnPropertyDescriptor: own, assign, freeze } = Object;
  const { apply } = Reflect;
  const { min } = Math;
  const method = (target, key, value) =>
    defineProperty(target, key, { __proto__: null, value, writable: true, configurable: true, enumerable: true });
  const getter = (target, key, get, set) =>
    defineProperty(target, key, { __proto__: null, get, set, configurable: true, enumerable: true });

  // ----- events -----

  const targets = window.EventTarget.prototype;
  const listen = targets.addEventListener;
  const send = targets.dispatchEvent;

  // Nodes the browser pointed at, for the next call: at most two.
  let first;
  let second;
  let count = 0;
  const take = () => {
    const taken = { __proto__: null, first, second };
    first = second = undefined;
    count = 0;
    return taken;
  };
  // Closed shadow roots by host: from outside no path leads into them.
  const closed = new WeakMap();
  const { composedPath: path, stopImmediatePropagation: stop } = Event.prototype;
  const { get: listener } = own(Event.prototype, 'currentTarget');
  const pointed = (e) => {
    const node = apply(path, e, [])[0];
    if (apply(listener, e, []) === window) count++;
    if (count < 2) first = node;
    else second = node;
    if (!closed.has(node)) apply(stop, e, []);
  };
  const hear = () => apply(listen, window, [probe, pointed, true]);
  hear();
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
  method(targets, 'dispatchEvent', function dispatchEvent(event) {
    const go = apply(send, this ?? window, [event]);
    if (go && event.type === 'click') tellHost('activate', this);
    return go;
  });
  const click = window.HTMLElement.prototype.click;
  method(window.HTMLElement.prototype, 'click', function () {
    if (this.disabled) return;
    const kind = this.localName === 'input' && this.type;
    if (kind === 'checkbox' || kind === 'radio') return void apply(click, this, []);
    const event = new PointerEvent('click', { bubbles: true, cancelable: true, composed: true, view: window });
    if (apply(send, this, [event])) tellHost('activate', this);
  });

  // ----- text selection in controls -----

  let range;
  for (const type of ['HTMLInputElement', 'HTMLTextAreaElement']) {
    const p = window[type].prototype;
    range = p.setSelectionRange;
    const select = function setSelectionRange(start, end, direction = 'none') {
      const max = this.value.length;
      end = min(end >>> 0, max);
      start = min(start >>> 0, end);
      apply(range, this, [start, end, direction]);
      tellHost('select', start, end, this);
    };
    method(p, 'setSelectionRange', select);
    method(p, 'select', function () { apply(select, this, [0, this.value.length]); });
    method(p, 'setRangeText', function setRangeText(text, start = this.selectionStart, end = this.selectionEnd) {
      const old = this.value;
      this.value = old.slice(0, start) + text + old.slice(end);
      apply(select, this, [start + text.length, start + text.length]);
    });
  }

  // ----- navigation -----

  // The prelude does all of it, and the browser keeps the entries. What is left
  // to do here is to go to a fragment of this document: script hears of that
  // with `popstate` too, and the browser has to scroll there.
  const goToFragment = (url, replace, user, element) => {
    const asked = internals.navigation;
    const type = replace ? 'replace' : 'push';
    if (asked !== undefined && !asked.ask(type, url, { __proto__: null, same: true, hash: true, user, element })) return;
    const old = href;
    const from = steps.list[steps.at];
    if (!moveTo(url)) return;
    enter(url, replace, null, asked?.state());
    tellHost('fragment');
    asked?.entered(type, from);
    dispatch(window, new PopStateEvent('popstate', { state: null }), true);
    later(() => dispatch(window, new HashChangeEvent('hashchange', { oldURL: old, newURL: url }), true), 0);
  };
  const later = window.setTimeout;
  const place = internals.placeOf(location);
  const go = (to, kind = 0) => {
    const text = `${to}`;
    // A reference is relative to the document that calls.
    const url = native.resolveFor(text);
    if (url === null) throw new DOMException(`'${text}' is not a valid URL`, 'SyntaxError');
    if (begins(url, 'javascript:')) {
      // The browser refuses it, whatever the policies say.
      rare(8).maySteer();
      return void tellHost('go', url);
    }
    if (url === href || !apply(includes, url, ['#']) || beforeHash(url) !== beforeHash(href)) return navigate(url, kind);
    // Throws if the script that calls may not lead this window: the functions
    // of a location can be called by other documents.
    rare(8).maySteer();
    goToFragment(url, kind === 1, false);
  };
  place.navigate = go;
  for (const target of [window, document]) getter(target, 'location', () => location, (v) => go(v));

  // ----- forms -----

  const F = window.HTMLFormElement.prototype;
  const request = F.requestSubmit;
  let submitter = null;
  method(F, 'submit', function submit() {
    tellHost('submit', this, submitter);
  });
  // A control of the form can have the name of one of these.
  const submitBy = function requestSubmit(by = null) {
    submitter = by;
    try { apply(request, this, [by]); } finally { submitter = null; }
  };
  method(F, 'requestSubmit', submitBy);
  const reset = function reset() {
    if (apply(send, this, [new Event('reset', { bubbles: true, cancelable: true })])) tellHost('reset', this);
  };
  method(F, 'reset', reset);

  // ----- viewport, visibility -----

  let visible = true;
  const D = window.Document.prototype;
  getter(D, 'visibilityState', () => (visible ? 'visible' : 'hidden'));
  getter(D, 'hidden', () => !visible);
  const media = window.matchMedia;
  const lists = new Set();
  const { deref } = WeakRef.prototype;
  method(window, 'matchMedia', (query) => {
    const list = media(query);
    lists.add({ list: new WeakRef(list), matches: list.matches });
    return list;
  });

  // ----- what the browser calls -----

  const api = {
    submit() {
      const { first: form, second: by } = take();
      if (form) apply(submitBy, form, [by ?? null]);
    },
    reset() {
      const { first: form } = take();
      if (form) apply(reset, form, []);
    },
    caret(start, end) {
      const { first: e } = take();
      if (e) apply(range, e, [start, end]);
    },
    fire(type) { apply(send, window, [new Event(type)]); },
    resized(width, height, ratio) {
      assign(window, { innerWidth: width, innerHeight: height, outerWidth: width, outerHeight: height,
        devicePixelRatio: ratio });
      assign(window.visualViewport ?? {}, { width, height });
      api.fire('resize');
      api.asked();
    },
    // What media queries ask for may be different.
    asked() {
      lists.forEach((l) => {
        const list = apply(deref, l.list, []);
        if (!list) return void lists.delete(l);
        if (list.matches === l.matches) return;
        l.matches = list.matches;
        apply(send, list, [new MediaQueryListEvent('change', { media: list.media, matches: l.matches })]);
      });
    },
    seen(on) { visible = on; },
    leave() {
      const event = new Event('pagehide');
      defineProperty(event, 'persisted', { __proto__: null, value: false });
      apply(send, window, [event]);
      if (visible) {
        visible = false;
        apply(send, document, [new Event('visibilitychange', { bubbles: true })]);
      }
      api.fire('unload');
    },
    // The document was opened anew, and had `url` before.
    opened(url) {
      hear();
      if (href !== url) tellHost('opened', href);
    },
    // The user goes there, by a link if the browser pointed at one.
    fragment(url) { goToFragment(url, false, true, take().first); },
  };
  defineProperty(window, name, { __proto__: null, value: freeze(api) });
})
