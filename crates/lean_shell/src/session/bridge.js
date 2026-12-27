// Connects a page to the browser around it: clicks made by script, the
// caret in controls, navigation, history and forms. Runs before any script
// of the page.
//
// What the browser has to know goes through `tellHost`, which no page sees (see
// `LiveHost::told`). What the bridge offers is nothing a page could not do to
// itself.
//
// A page can replace every method and every constructor, also for the other
// documents of its origin. So what is used after the start is taken here, and
// what decides something does without methods of arrays, strings and regular
// expressions, and without `[a, b] = list`. `href`, `navigate`,
// `holdBlob`, `internals` and `native` are those of the prelude, and so are `Map` and
// `WeakMap`, which have methods of their own.
(function (name, probe, seenAtFirst) {
  'use strict';
  const window = globalThis;
  const {
    document, location, Event, PointerEvent, MediaQueryListEvent, DOMException, WeakRef,
  } = window;
  const { defineProperty, getOwnPropertyDescriptor: own, assign, freeze } = Object;
  const { apply } = Reflect;
  const method = (target, key, value) =>
    defineProperty(target, key, { __proto__: null, value, writable: true, configurable: true, enumerable: true });
  const getter = (target, key, get, set) =>
    defineProperty(target, key, { __proto__: null, get, set, configurable: true, enumerable: true });

  // What the browser does with it: the page as a PDF file.
  method(window, 'print', function print() { tellHost('print'); });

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
  // The browser does that once the script is done, with what the link says now.
  const follow = (target) => {
    // Commands and popovers take effect before click() returns.
    if (internals.activateButton(target)) return;
    const blob = tellHost('activate', target);
    if (blob !== undefined) holdBlob(blob, target);
  };
  method(targets, 'dispatchEvent', function dispatchEvent(event) {
    const go = apply(send, this ?? window, [event]);
    if (go && event.type === 'click') follow(this);
    return go;
  });
  const click = window.HTMLElement.prototype.click;
  method(window.HTMLElement.prototype, 'click', function () {
    if (this.disabled) return;
    const kind = this.localName === 'input' && this.type;
    if (kind === 'checkbox' || kind === 'radio') return void apply(click, this, []);
    const event = new PointerEvent('click', { bubbles: true, cancelable: true, composed: true, view: window });
    if (apply(send, this, [event])) follow(this);
  });

  // ----- navigation -----

  // The prelude does all of it, and the browser keeps the entries.
  const place = internals.placeOf(location);
  const go = (to, kind = 0) => {
    const text = `${to}`;
    // A reference is relative to the document that calls.
    const url = native.resolveFor(text);
    if (url === null) throw new DOMException(`'${text}' is not a valid URL`, 'SyntaxError');
    navigate(url, kind);
  };
  place.navigate = go;
  for (const target of [window, document]) getter(target, 'location', () => location, (v) => go(v));

  // ----- forms -----

  const F = window.HTMLFormElement.prototype;
  const request = F.requestSubmit;
  let submitter = null;
  method(F, 'submit', function submit() {
    if (internals.closesDialog(this, submitter)) return;
    tellHost('submit', this, submitter);
  });
  // A control of the form can have the name of one of these.
  const submitBy = function requestSubmit(by = null) {
    submitter = by;
    try { apply(request, this, [by]); } finally { submitter = null; }
  };
  method(F, 'requestSubmit', submitBy);
  const reset = function reset() {
    if (!apply(send, this, [new Event('reset', { bubbles: true, cancelable: true })])) return;
    internals.forgetEdits(this);
    tellHost('reset', this);
  };
  method(F, 'reset', reset);

  // ----- viewport, visibility -----

  // A tab may be opened in the back.
  let visible = seenAtFirst !== 'hidden';
  const D = window.Document.prototype;
  // Documents that scripts have made are never seen.
  getter(D, 'visibilityState', function () { return visible && !inert.has(this) ? 'visible' : 'hidden'; });
  getter(D, 'hidden', function () { return !visible || inert.has(this); });
  const media = window.matchMedia;
  const lists = new Set();
  const { deref } = WeakRef.prototype;
  method(window, 'matchMedia', (query) => {
    const list = media(query);
    lists.add({ list: new WeakRef(list), matches: list.matches });
    return list;
  });

  // How the page is seen, and `visualViewport` once that was anything but usual.
  let look = { __proto__: null, scale: 1, left: 0, top: 0 };
  let lens;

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
      if (e) internals.setCaret(e, start, end);
    },
    // A click of the user ends `indeterminate`, and a cancelled one brings it back.
    mixed(on) {
      const { first: e } = take();
      if (e) internals.setMixed(e, on, true);
    },
    fire(type) { apply(send, window, [new Event(type)]); },
    resized(width, height, ratio) {
      // What the prelude itself goes by.
      innerWidth = width;
      innerHeight = height;
      pixelRatio = ratio;
      assign(window, { innerWidth: width, innerHeight: height, outerWidth: width, outerHeight: height,
        devicePixelRatio: ratio });
      const seen = window.visualViewport ?? {};
      assign(seen, { width: width / look.scale, height: height / look.scale });
      api.fire('resize');
      if (seen === lens) apply(send, lens, [new Event('resize')]);
      api.asked();
    },
    // The user has magnified the page, or moves in it then.
    looks(scale, left, top) {
      if (!lens) {
        lens = window.visualViewport;
        if (!lens || typeof lens !== 'object') return void (lens = undefined);
        getter(lens, 'pageLeft', () => window.scrollX + look.left);
        getter(lens, 'pageTop', () => window.scrollY + look.top);
      }
      const larger = scale !== look.scale;
      const moved = left !== look.left || top !== look.top;
      look = { __proto__: null, scale, left, top };
      assign(lens, { scale, offsetLeft: left, offsetTop: top, width: innerWidth / scale, height: innerHeight / scale });
      if (larger) apply(send, lens, [new Event('resize')]);
      if (moved) apply(send, lens, [new Event('scroll')]);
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
    // `beforeprint` and `afterprint`.
    printing(type) { apply(send, window, [new Event(type)]); },
    // Asks whether the page wants to hold the user back.
    unloading() {
      const event = new Event('beforeunload', { cancelable: true });
      defineProperty(event, 'returnValue', { __proto__: null, value: '', writable: true });
      apply(send, window, [event]);
      return event.defaultPrevented || event.returnValue !== '';
    },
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
  };
  defineProperty(window, name, { __proto__: null, value: freeze(api) });
})
