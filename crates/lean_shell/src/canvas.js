// Tells the browser which pictures script loads, as it has to fetch those that
// are drawn on a canvas. See `canvas.rs`. Runs before any script of the page.
//
// A message is a console message that starts with a secret; the question for the
// natural size behind it says which element it is about, and the answer whether
// the picture is fetched. If so, `load` and `error` tell the truth.
(function (secret) {
  'use strict';
  const { document, console, HTMLImageElement, Promise, WeakMap } = globalThis;
  const P = HTMLImageElement.prototype;
  const { defineProperty, getOwnPropertyDescriptor: own } = Object;
  const { apply } = Reflect;
  const debug = console.debug;
  const { get, set } = own(P, 'src');
  const size = own(P, 'naturalWidth').get;
  const complete = own(P, 'complete').get;
  const { setAttribute } = globalThis.Element.prototype;
  const listen = globalThis.EventTarget.prototype.addEventListener;
  const byTag = document.getElementsByTagName;
  const canvases = apply(byTag, document, ['canvas']);
  const waiting = new WeakMap();
  const wait = (image) => {
    const w = {};
    w.done = new Promise((yes, no) => { w.yes = yes; w.no = no; });
    w.done.catch(() => {});
    waiting.set(image, w);
    const end = (e) => {
      if (!e.isTrusted || waiting.get(image) !== w) return;
      waiting.delete(image);
      if (e.type === 'load') w.yes();
      else w.no(new globalThis.DOMException('the picture cannot be decoded', 'EncodingError'));
    };
    apply(listen, image, ['load', end, { once: true, capture: true }]);
    apply(listen, image, ['error', end, { once: true, capture: true }]);
  };
  defineProperty(P, 'src', {
    configurable: true,
    enumerable: true,
    get,
    set(v) {
      v = `${v}`;
      apply(setAttribute, this, ['src', v]);
      const cors = this.crossOrigin;
      debug(secret + ((canvases.length ? 1 : 0) + (cors === null ? 0 : 2) + (cors === 'use-credentials' ? 4 : 0)) + apply(get, this, []));
      if (apply(size, this, []) === 4294967295) wait(this);
      else {
        waiting.delete(this);
        apply(set, this, [v]);
      }
    },
  });
  defineProperty(P, 'complete', {
    configurable: true,
    enumerable: true,
    get() { return !waiting.has(this) && apply(complete, this, []); },
  });
  defineProperty(P, 'decode', {
    configurable: true,
    enumerable: true,
    writable: true,
    async value() { await waiting.get(this)?.done; },
  });
})
