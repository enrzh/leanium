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
  const { defineProperty, getOwnPropertyDescriptor: own, freeze } = Object;
  const { apply } = Reflect;
  const method = (target, key, value) =>
    defineProperty(target, key, { __proto__: null, value, writable: true, configurable: true, enumerable: true });
  const getters = (target, members) => {
    for (const key of each(ownKeys(members))) defineProperty(target, key, setPrototypeOf(own(members, key), null));
  };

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
  const originalClick = window.HTMLElement.prototype.click;
  const clickAndFollow = function () {
    const event = new PointerEvent('click', { bubbles: true, cancelable: true, composed: true, view: window });
    if (apply(send, this, [event])) follow(this);
  };
  method(window.HTMLElement.prototype, 'click', function click() {
    const kind = this.localName === 'input' && this.type;
    if (kind === 'checkbox' || kind === 'radio') return void apply(originalClick, this, []);
    runClick(this, clickAndFollow);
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
  // The setters of `window.location` and `document.location` ask here, too.
  place.navigate = go;

  // ----- forms -----

  const F = window.HTMLFormElement.prototype;
  const request = F.requestSubmit;
  const { encodeURIComponent } = window;
  const wellFormed = String.prototype.toWellFormed;
  const component = value => encodeURIComponent(apply(wellFormed, value, []));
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
  internals.viewHidden = !visible;
  const D = window.Document.prototype;
  // Documents that scripts have made are never seen.
  getters(D, {
    get visibilityState() { return visible && !inert.has(this) ? 'visible' : 'hidden'; },
    get hidden() { return !visible || inert.has(this); },
  });
  const media = window.matchMedia;
  const lists = new Set();
  const { deref } = WeakRef.prototype;
  const matchMedia = (query) => {
    const list = media(query);
    lists.add({ list: new WeakRef(list), matches: list.matches });
    return list;
  };
  method(window, 'matchMedia', matchMedia);

  // ----- what the browser calls -----

  const api = {
    submit() {
      const { first: form, second: by } = take();
      if (form) apply(submitBy, form, [by ?? null]);
    },
    postEntries() {
      const { first: form, second: by } = take();
      if (!form) return;
      // The constructor dispatches formdata and snapshots the edited list.
      // Escape only for transport. The host applies the document encoding.
      const data = new (the('FormData'))(form, by);
      const pairs = internals.formPairs(data);
      const files = [];
      let result = '';
      for (const { 0: key, 1: value } of each(pairs)) {
        if (result) result += '&';
        result += component(key);
        if (typeof value === 'string') {
          result += '=' + component(value);
        } else {
          // A colon after the key consumes the next file. Only a private File slot
          // can supply a handle, never a field name or a filename.
          result += ':';
          const id = internals.fileId(value);
          if (id !== undefined) listPush(files, id);
          else listAdd(files, `${value.name}`, `${value.type}`, internals.blobBytes(value));
        }
      }
      return rare(6).postFiles(files) ? result : undefined;
    },
    reset() {
      const { first: form } = take();
      if (form) apply(reset, form, []);
    },
    caret(start, end) {
      const { first: e } = take();
      if (e) internals.setCaret(e, start, end);
    },
    beforeRadio() {
      const { first: e } = take();
      if (e) internals.beforeRadio(e);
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
      api.fire('resize');
      if (values.visualViewport) apply(send, values.visualViewport, [new Event('resize')]);
      api.asked();
    },
    // The user has magnified the page, or moves in it then.
    looks(scale, left, top) {
      const lens = the('visualViewport');
      const look = recordOf(lens, 'VisualViewport');
      const larger = scale !== look.scale;
      const moved = left !== look.offsetLeft || top !== look.offsetTop;
      look.scale = scale;
      look.offsetLeft = left;
      look.offsetTop = top;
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
    seen(on) {
      visible = on;
      internals.viewHidden = !on;
      if (!on) internals.stopView?.();
    },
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
