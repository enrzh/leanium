// The part of the web API that is not worth crossing into native code for:
// events, observers, storage, location, console. Runs once per context, before
// any page script. `native` holds the functions of bindings.rs and web.rs.
//
// This is the first of the parts that runtime.rs joins into one function:
// prelude.js (events, window), prelude_dom.js, prelude_shorthands.js,
// prelude_text.js (`innerText`), prelude_inputs.js (values and selection of
// controls), prelude_html.js (interfaces per tag), prelude_net.js (URL, fetch,
// encodings), prelude_more.js, prelude_work.js
// (messages, workers), prelude_canvas.js, prelude_webgl.js, prelude_idb.js, prelude_events.js,
// prelude_media.js, prelude_mse.js, prelude_frames.js, prelude_service.js, prelude_locks.js, prelude_audio.js, prelude_capture.js, prelude_calls.js, prelude_url_pattern.js, prelude_user.js, prelude_handles.js, prelude_sites.js, prelude_compat.js, what `bootstrap.list` names, and
// prelude_end.js. Classes that not every page uses sit
// behind `lazy` or `section`, so that a page pays only for those it touches.
(function (native, window) {
  'use strict';
  const { apply, ownKeys } = window.Reflect;
  const { assign, defineProperty, defineProperties, create, freeze, getPrototypeOf, setPrototypeOf, getOwnPropertyDescriptor } = window.Object;
  const objectPrototype = window.Object.prototype;
  const objectValueOf = objectPrototype.valueOf;
  // The static functions as they are now: from here on, these names do not mean
  // what a page may have made of them.
  const keepStatics = (from, to) => {
    const keys = ownKeys(from);
    for (let i = 0; i < keys.length; i++) defineProperty(to, keys[i], getOwnPropertyDescriptor(from, keys[i]));
    return freeze(to);
  };
  const plainObject = window.Object;
  const Object = keepStatics(plainObject, (v) => plainObject(v));
  const Reflect = keepStatics(window.Reflect, { __proto__: null });
  const JSON = keepStatics(window.JSON, { __proto__: null });
  const Math = keepStatics(window.Math, { __proto__: null });
  // For V8, an object that has been a prototype has one shape of its own, and
  // not one more for each of its properties, all of which stay.
  // Functions that few pages need, in groups: see `RARE` in `bindings.rs`.
  const rare = (n) => rare[n] ??= native.part(n);
  setPrototypeOf(rare, null);
  // Not all of them are there in every document. A page must not see the object
  // through a getter of `Object.prototype` with such a name.
  setPrototypeOf(native, null);
  create(native);
  // A page may replace the methods of every built-in, for its own document and
  // for others of its origin. So nothing that the page must not see, and no
  // decision that it must not change, may go through them: not through a method
  // of an array, a string or a regular expression, and neither through `...` or
  // a pattern like `[a, b]`, which ask the array for its iterator. So here
  // `...` and `for (const x of ...)` always go through `each`, what an array
  // holds is taken apart by `{ 0: a, 1: b }`, and lists of what is inside are
  // changed and searched with the functions below. A test looks for that:
  // `preludes_walk_nothing_by_the_iterator_of_the_page`.
  const { charCodeAt: unitAt, trim: trimText } = String.prototype;
  const { ArrayBuffer: CallBuffer, Uint8Array: CallBytes } = window;
  const { isView: bufferView } = CallBuffer;
  const { startsWith, includes, indexOf, lastIndexOf, toLowerCase, split, slice: cut } = String.prototype;
  const arrayPrototype = Array.prototype;
  const { slice } = arrayPrototype;
  const { isArray } = Array;
  const { iterator } = Symbol;
  const { stringify } = JSON;
  const asText = String;
  // The source of a function, for `world.js`.
  const { toString: functionText } = window.Function.prototype;
  // Keep the original for world.js and for everything outside this script.
  // A strict method preserves the receiver (including null) and cannot be constructed.
  defineProperty(window.Function.prototype, 'toString', { __proto__: null, value: {
    toString() {
      if (typeof this === 'function') {
        let name = rare(9).preludeName(this);
        if (name === '') name = computedNames.get(this) ?? native.kinOf?.(0, this)?.internals.computedNames.get(this) ?? '';
        if (name !== undefined) return `function ${name}() { [native code] }`;
      }
      return apply(functionText, this, []);
    },
  }.toString });
  const begins = (text, start) => apply(startsWith, text, [start]);
  const beforeHash = (url) => {
    const at = apply(indexOf, url, ['#']);
    return at < 0 ? url : apply(cut, url, [0, at]);
  };
  // The items of an array, for `for`, `...` and constructors of collections:
  // its own iterator and the result of each step in one. Whatever else has an
  // iterator is asked for that, which for the collections below is this as well.
  class Walk {
    constructor(list) {
      this.list = list;
      this.at = 0;
      this.value = undefined;
      this.done = false;
    }
    next() {
      if (this.at < this.list.length) {
        this.value = this.list[this.at++];
      } else {
        this.value = undefined;
        this.done = true;
      }
      return this;
    }
    [iterator]() { return this; }
  }
  setPrototypeOf(Walk.prototype, null);
  const each = (list) => (isArray(list) ? new Walk(list) : list);
  // Only for sequences supplied by script, including arrays. Use the method
  // already read when choosing between a sequence and a record.
  const pageSequence = (value, method = value[iterator]) => ({
    __proto__: null, [iterator]: () => apply(method, value, []),
  });
  // Internal pairs passed to a public constructor need a walk at both levels.
  const walkPairs = (pairs) => each(listMap(pairs, (pair) => each(pair)));
  // What a page may put in the place of a method of an array, it can have called
  // with the array. These do the same without.
  // To write behind the end asks the prototype for a setter first.
  const listPush = (list, value) => {
    const at = list.length;
    if (getPrototypeOf(arrayPrototype) === objectPrototype && !(at in arrayPrototype)) list[at] = value;
    else defineProperty(list, at, { __proto__: null, value, writable: true, enumerable: true, configurable: true });
    return at + 1;
  };
  const listAdd = (list, ...values) => {
    for (let i = 0; i < values.length; i++) listPush(list, values[i]);
  };
  // Those of V8 that make an array would ask the old one for its constructor.
  // The rest of the arguments makes a new one without that, with places of its
  // own, so whatever is written there asks no prototype.
  const packed = (...items) => items;
  const copyOf = (list) => {
    if (list.length <= 1000) return apply(packed, undefined, list);
    const out = [];
    for (let i = 0; i < list.length; i++) listPush(out, list[i]);
    return out;
  };
  const listPut = (list, at, value) => {
    if (at < list.length) list[at] = value;
    else listPush(list, value);
  };
  const listSlice = (list, from = 0, to = list.length) => {
    if (from === 0 && to === list.length) return copyOf(list);
    const out = [];
    const end = to < 0 ? list.length + to : to < list.length ? to : list.length;
    for (let i = from >= 0 ? from : list.length + from > 0 ? list.length + from : 0; i < end; i++) listPush(out, list[i]);
    return out;
  };
  const listFilter = (list, f) => {
    const out = copyOf(list);
    let count = 0;
    for (let i = 0; i < list.length; i++) {
      const item = list[i];
      if (f(item, i, list)) listPut(out, count++, item);
    }
    out.length = count;
    return out;
  };
  const listMap = (list, f) => {
    const out = copyOf(list);
    let count = 0;
    for (; count < list.length; count++) listPut(out, count, f(list[count], count, list));
    out.length = count;
    return out;
  };
  const listFlatMap = (list, f) => {
    const out = [];
    for (let i = 0; i < list.length; i++) {
      const made = f(list[i], i, list);
      if (!isArray(made)) listPush(out, made);
      else for (let k = 0; k < made.length; k++) listPush(out, made[k]);
    }
    return out;
  };
  const listFlat = (list) => listFlatMap(list, (x) => x);
  const listConcat = (one, two) => listFlat([one, two]);
  const listEach = (list, f) => {
    for (let i = 0; i < list.length; i++) f(list[i], i, list);
  };
  const listFindIndex = (list, f) => {
    for (let i = 0; i < list.length; i++) if (f(list[i], i, list)) return i;
    return -1;
  };
  const listFind = (list, f) => {
    for (let i = 0; i < list.length; i++) {
      const item = list[i];
      if (f(item, i, list)) return item;
    }
  };
  const listFindLast = (list, f) => {
    for (let i = list.length - 1; i >= 0; i--) {
      const item = list[i];
      if (f(item, i, list)) return item;
    }
  };
  const listIndexOf = (list, item) => {
    for (let i = 0; i < list.length; i++) if (list[i] === item) return i;
    return -1;
  };
  const listSome = (list, f) => listFindIndex(list, f) >= 0;
  const listEvery = (list, f) => {
    for (let i = 0; i < list.length; i++) if (!f(list[i], i, list)) return false;
    return true;
  };
  const listReduce = (list, f, ...first) => {
    let i = first.length === 0 ? 1 : 0;
    let all = i === 0 ? first[0] : list[0];
    for (; i < list.length; i++) all = f(all, list[i], i, list);
    return all;
  };
  const listSplice = (list, at, count = list.length - at, ...added) => {
    const out = listSlice(list, at, at + count);
    const rest = listSlice(list, at + count);
    if (at < list.length) list.length = at;
    for (let i = 0; i < added.length; i++) listPush(list, added[i]);
    for (let i = 0; i < rest.length; i++) listPush(list, rest[i]);
    return out;
  };
  const listUnshift = (list, value) => {
    listPush(list, value);
    for (let i = list.length - 1; i > 0; i--) list[i] = list[i - 1];
    list[0] = value;
  };
  const listLast = (list) => (list.length === 0 ? undefined : list[list.length - 1]);
  // These write to no new place.
  const { shift: takeFirst, pop: takeLast, sort: putInOrder, reverse: turnAround } = arrayPrototype;
  const listShift = (list) => apply(takeFirst, list, []);
  const listPop = (list) => apply(takeLast, list, []);
  const listSort = (list, order) => apply(putInOrder, list, [order]);
  const listReverse = (list) => apply(turnAround, list, []);
  // Promises. What is made here is what the page knows as such, but `then`, the
  // constructor and its functions are those from before any script of the page.
  const { Promise: NativePromise, queueMicrotask } = window;
  const { prototype: promisePrototype } = NativePromise;
  const { then: promiseThen } = promisePrototype;
  // `then` asks the promise for its constructor and that for a species, and `resolve` asks
  // for the first. A page can put a getter there, which would get the promise. As long as it
  // has not, nothing is done, for V8 is faster then.
  const { species } = Symbol;
  const { get: speciesOfPromise } = getOwnPropertyDescriptor(NativePromise, species);
  const isPromiseUntouched = () => {
    const made = getOwnPropertyDescriptor(promisePrototype, 'constructor');
    if (made === undefined || !Object.hasOwn(made, 'value') || made.value !== NativePromise) return false;
    const kind = getOwnPropertyDescriptor(NativePromise, species);
    return kind !== undefined && Object.hasOwn(kind, 'get') && kind.get === speciesOfPromise;
  };
  // Else the promise has a constructor of its own for as long as `f` runs, which is nothing
  // of the page. Only one that the page has frozen cannot get it, so the page has that.
  const withConstructor = (promise, constructor, f) => {
    const own = getOwnPropertyDescriptor(promise, 'constructor');
    if (!Reflect.defineProperty(promise, 'constructor', { __proto__: null, value: constructor, configurable: true })) return f();
    try {
      return f();
    } finally {
      if (own === undefined) Reflect.deleteProperty(promise, 'constructor');
      else Reflect.defineProperty(promise, 'constructor', setPrototypeOf(own, null));
    }
  };
  // A promise that settles another one is asked by V8 later, when it calls its `then`.
  // Then this stands for it.
  const instead = (value) => (typeof value === 'object' && value !== null && !isPromiseUntouched() && getPrototypeOf(value) === promisePrototype
    ? { __proto__: null, then: (done, failed) => { whenSettled(value, done, failed); } }
    : value);
  const passing = (f) => (typeof f === 'function' ? (value) => instead(f(value)) : f);
  const whenSettled = (promise, done, failed) => {
    const isPlain = getPrototypeOf(promise) === promisePrototype && !Object.hasOwn(promise, 'constructor') && isPromiseUntouched();
    const run = () => apply(promiseThen, promise, isPlain ? [done, failed] : [passing(done), passing(failed)]);
    // Without a constructor it is that of V8.
    return isPlain ? run() : withConstructor(promise, undefined, run);
  };
  // For a promise that no page gets: so `await` does not ask the page what to do with it, which
  // could put in an answer of its own.
  const ownPromise = (promise) => defineProperty(promise, 'constructor', { __proto__: null, value: NativePromise, configurable: true });
  const { resolve: promiseResolve, reject: promiseReject } = NativePromise;
  const Promise = function (run) { return new NativePromise(run); };
  defineProperty(Promise, 'prototype', { __proto__: null, value: NativePromise.prototype });
  Promise.resolve = (value) => {
    const run = () => apply(promiseResolve, NativePromise, [value]);
    const isAsked = typeof value === 'object' && value !== null && !isPromiseUntouched() && getPrototypeOf(value) === promisePrototype;
    return isAsked ? withConstructor(value, NativePromise, run) : run();
  };
  Promise.reject = (error) => apply(promiseReject, NativePromise, [error]);
  Promise.withResolvers = () => {
    const d = create(null);
    d.promise = new NativePromise((resolve, reject) => { d.resolve = resolve; d.reject = reject; });
    return d;
  };
  Promise.allSettled = (list) => new NativePromise((resolve) => {
    const out = [];
    let left = list.length;
    if (left === 0) resolve(out);
    for (let i = 0; i < list.length; i++) {
      listPush(out, undefined);
      const settle = (result) => {
        out[i] = result;
        if (--left === 0) resolve(out);
      };
      whenSettled(Promise.resolve(list[i]), (value) => settle({ status: 'fulfilled', value }), (reason) => settle({ status: 'rejected', reason }));
    }
  });
  Promise.all = (list) => new NativePromise((resolve, reject) => {
    const out = [];
    let left = list.length;
    if (left === 0) resolve(out);
    for (let i = 0; i < list.length; i++) {
      listPush(out, undefined);
      whenSettled(Promise.resolve(list[i]), (value) => {
        out[i] = value;
        if (--left === 0) resolve(out);
      }, reject);
    }
  });
  // Collections with methods of their own. What a page gets is a `PageMap`.
  const { Map: PageMap, Set: PageSet } = window;
  // A stats report hands page iterators to script, never our private Steps.
  const { entries: pageMapEntries, keys: pageMapKeys, values: pageMapValues } = PageMap.prototype;
  const keepOwn = (Base) => {
    const Own = class extends Base {};
    for (const key of each(ownKeys(Base.prototype))) {
      if (key !== 'constructor') defineProperty(Own.prototype, key, getOwnPropertyDescriptor(Base.prototype, key));
    }
    // The iterators that V8 makes have the `next` that the page sees.
    class Steps {
      constructor(steps, next) {
        this.steps = steps;
        this.step = next;
      }
      next() { return apply(this.step, this.steps, []); }
      [iterator]() { return this; }
    }
    setPrototypeOf(Steps.prototype, null);
    for (const key of each(['keys', 'values', 'entries', iterator])) {
      const start = Own.prototype[key];
      if (start === undefined) continue;
      const { next } = getPrototypeOf(apply(start, new Own(), []));
      defineProperty(Own.prototype, key, { value() {
        return new Steps(apply(start, this, []), next);
      } });
    }
    setPrototypeOf(Own.prototype, null);
    return Own;
  };
  const { 0: Map, 1: Set, 2: WeakMap, 3: WeakSet } = listMap([PageMap, PageSet, window.WeakMap, window.WeakSet], keepOwn);
  const PrivateRef = keepOwn(window.WeakRef);
  // V8 leaves the internal name empty for functions with computed keys.
  // Remember the name at creation, before a page can replace it with a getter.
  const computedNames = new WeakMap();
  // For the files in `bootstrap.list`: a way to the embedder that script cannot
  // see, see `JsHost::told`.
  const { tellHost } = native;
  const {
    EventTarget, Node, Document, DocumentFragment, CharacterData, Text, Comment,
    Element, HTMLElement, SVGElement, NodeList, HTMLCollection, HTMLAllCollection, DocumentType, ShadowRoot,
  } = window;
  const document = window.document;
  // `let`: a runtime made from a snapshot sets them again in `configure`.
  let { 0: userAgent, 1: languages, 2: startUrl, 3: innerWidth, 4: innerHeight, 5: pixelRatio, 6: workerPort, 7: workerName, 8: ownOrigin, 9: takesSources, 10: services, 11: secureCreator, 12: showsPdf } = native.environment();
  let inWorker = false;
  let credentialsEnabled = false;
  // Always the same list; `configure` forgets it.
  let languageList = null;
  const languagesNow = () => languageList ??= freeze(apply(split, languages, [',']));
  // What V8 has put on the global object.
  const languageNames = listFilter(ownKeys(window), (name) => typeof name === 'string'
    && !/^(HTML|SVG|Node|Document|Element$|EventTarget$|CharacterData$|Text$|Comment$|document$|\w+AnimationFrame$)/.test(name));

  const expose = (name, value) =>
    defineProperty(window, name, { value, writable: true, configurable: true, enumerable: false });
  // Values of globals that are made on first use, and how: name -> function of
  // the name. Whatever the page does to the property of the window, `the` tells
  // the real one.
  const values = create(null);
  const makers = create(null);
  const the = (name) => values[name] ?? (values[name] = makers[name](name));
  // Keep the accessor on first read. Only assignment to a replaceable
  // attribute makes a data property, leaving the original getter usable.
  const windowAttribute = (name, replaceable, members) => {
    const d = getOwnPropertyDescriptor(members ?? { get [name]() { return the(name); } }, name);
    if (replaceable) d.set = getOwnPropertyDescriptor({
      set [name](value) {
        defineProperty(window, name, { __proto__: null, value, writable: true, enumerable: true, configurable: true });
      },
    }, name).set;
    if (d.get) computedNames.set(d.get, 'get ' + name);
    if (d.set) computedNames.set(d.set, 'set ' + name);
    defineProperty(window, name, setPrototypeOf(d, null));
  };
  const lazy = (names, make, visible = false) => {
    for (const name of each(names.split(' '))) {
      makers[name] = make;
      switch (name) {
        case 'navigator': case 'customElements': case 'history': case 'crypto': case 'trustedTypes':
        case 'localStorage': case 'sessionStorage': case 'indexedDB': case 'cookieStore': case 'caches':
          windowAttribute(name, false);
          break;
        case 'navigation': case 'screen': case 'visualViewport': case 'clientInformation':
        case 'locationbar': case 'menubar': case 'personalbar': case 'scrollbars': case 'statusbar': case 'toolbar':
        case 'scheduler': case 'performance':
          windowAttribute(name, true);
          break;
        default: native.provide(name, visible);
      }
    }
  };
  // Several that are made together, by a function that returns them all. Most
  // pages use few interfaces, and each function that exists costs memory.
  const section = (names, make, visible) => lazy(names, (name) => assign(values, make())[name], visible);
  // Whether something is an instance of a lazy interface, without making it.
  const isA = (name, value) => values[name] !== undefined && value instanceof values[name];
  // Gives an object the prototype of a lazy interface.
  const as = (name, object) => setPrototypeOf(object, the(name).prototype);
  const InvocationError = window.TypeError;
  const badReceiver = () => { throw new InvocationError('Illegal invocation'); };
  // One weak table, only when an instance needs it. Keep the data separate
  // from page properties, including when the page replaces a prototype.
  let recordsByObject;
  const saveRecord = (object, kind, data) => {
    setPrototypeOf(data, null);
    defineProperty(data, 'interfaceName', { __proto__: null, value: kind });
    (recordsByObject ??= new WeakMap()).set(object, data);
    return object;
  };
  const makeRecord = (kind, data) => saveRecord(create(the(kind).prototype), kind, data);
  const recordOf = (object, kind) => {
    const data = recordsByObject?.get(object) ?? native.kinOf(0, object)?.internals.recordData(object);
    const actual = data?.interfaceName;
    if (actual === kind || (kind === 'PerformanceResourceTiming' && actual === 'PerformanceNavigationTiming')
        || (kind === 'PerformanceEntry' && data?.entryType !== undefined)
        || (kind === 'DOMRectReadOnly' && actual === 'DOMRect')
        || (kind === 'DOMPointReadOnly' && actual === 'DOMPoint')) return data;
    return badReceiver();
  };
  // Install before tag() so borrowed accessors use the receiver's realm.
  const recordFields = (cls, names, writable = false) => {
    const kind = cls.name;
    for (const key of each(apply(split, names, [' ']))) {
      const d = getOwnPropertyDescriptor({
        get [key]() { return recordOf(this, kind)[key]; },
        set [key](value) { recordOf(this, kind)[key] = +value; },
      }, key);
      d.enumerable = false;
      if (!writable) d.set = undefined;
      defineProperty(cls.prototype, key, setPrototypeOf(d, null));
    }
  };
  // A part of a string keeps all of it in memory. A name of a property does not.
  const copied = (text) => ownKeys({ [text]: 0 })[0];
  const define = (target, members) => {
    for (const key of each(ownKeys(members))) {
      const d = getOwnPropertyDescriptor(members, key);
      d.enumerable = typeof key === 'string';
      defineProperty(target, key, setPrototypeOf(d, null));
    }
  };
  // Numbers the names in a list, as properties of an interface.
  const constants = (cls, list) => listEach(apply(split, list, [' ']), (key, value) => {
    if (key === '-') return;
    for (const target of each([cls, cls.prototype])) defineProperty(target, key, { __proto__: null, value, enumerable: true });
  });
  // The prototypes of interfaces. Their objects are not plain ones to
  // `structuredClone`.
  const platform = new Map();
  // Their members as they were made: name -> an object with the same ones. A
  // page may have put something else in their place, which may well call the
  // function of another document to get here.
  const originals = create(null);
  // Whether there was another document of this origin when this one came.
  let lends = false;
  const { isPrototypeOf } = objectPrototype;
  // A member that also works for an object of another document of this origin.
  // Pages take functions that nobody has changed from an empty frame, and use
  // them for their own objects. What is private in a class is so per document,
  // so that one's own function has to do it.
  const lent = (proto, name, key, d) => {
    const pick = (self, part) => {
      if (self === null || (typeof self !== 'object' && typeof self !== 'function') || apply(isPrototypeOf, proto, [self])) return d[part];
      const kept = native.kinOf(0, self)?.originals[name];
      return kept && getOwnPropertyDescriptor(kept, key)?.[part] || d[part];
    };
    if (typeof d.value === 'function') {
      const { value } = getOwnPropertyDescriptor({ [key]() { return apply(pick(this, 'value'), this, arguments); } }, key);
      computedNames.set(value, key);
      defineProperty(value, 'length', { __proto__: null, value: d.value.length });
      return { __proto__: null, value, enumerable: true };
    }
    if (d.get === undefined && d.set === undefined) return { __proto__: null, enumerable: true };
    const both = getOwnPropertyDescriptor({
      get [key]() { return apply(pick(this, 'get'), this, []); },
      set [key](v) { apply(pick(this, 'set'), this, [v]); },
    }, key);
    if (d.get) computedNames.set(both.get, 'get ' + key);
    if (d.set) computedNames.set(both.set, 'set ' + key);
    return { __proto__: null, get: d.get && both.get, set: d.set && both.set, enumerable: true };
  };
  const tag = (cls, name = cls.name) => {
    computedNames.set(cls, name);
    platform.set(cls.prototype, name);
    const kept = originals[name] = create(null);
    // The members of a class are not enumerable by themselves, unlike those
    // of an interface.
    for (const target of each([cls.prototype, cls])) {
      const names = Object.getOwnPropertyNames(target);
      for (let i = 0; i < names.length; i++) {
        const key = names[i];
        if (key === 'constructor' || key === 'prototype' || key === 'length' && target === cls || key === 'name' && target === cls) continue;
        const d = getOwnPropertyDescriptor(target, key);
        if (d.enumerable || !d.configurable) continue;
        const ofObjects = target === cls.prototype;
        if (ofObjects) defineProperty(kept, key, setPrototypeOf(d, null));
        defineProperty(target, key, ofObjects && lends ? lent(target, name, key, d) : { __proto__: null, enumerable: true });
      }
    }
    defineProperty(cls.prototype, Symbol.toStringTag, { __proto__: null, value: name, configurable: true });
  };

  // V8 connects the prototypes of native interfaces, but not the constructors.
  const inheritStatics = (proto) => setPrototypeOf(proto.constructor, Object.getPrototypeOf(proto).constructor);

  // ----- errors -----

  const codes = {
    __proto__: null,
    IndexSizeError: 1, HierarchyRequestError: 3, WrongDocumentError: 4, InvalidCharacterError: 5,
    NoModificationAllowedError: 7, InvalidModificationError: 13, InvalidAccessError: 15, TypeMismatchError: 17, URLMismatchError: 21,
    NotFoundError: 8, NotSupportedError: 9, InUseAttributeError: 10, InvalidStateError: 11, SyntaxError: 12,
    NamespaceError: 14, InvalidNodeTypeError: 24, DataCloneError: 25, SecurityError: 18, NetworkError: 19, AbortError: 20, QuotaExceededError: 22, TimeoutError: 23,
  };
  class DOMException extends Error {
    constructor(message = '', name = 'Error') {
      super(message);
      // V8's uncaught exception formatter only reads data properties.
      const text = `${name}`;
      saveRecord(this, 'DOMException', { message: this.message, name: text });
      defineProperty(this, 'name', { __proto__: null, value: text, configurable: true });
    }
    get name() { return recordOf(this, 'DOMException').name; }
    get message() { return recordOf(this, 'DOMException').message; }
    get code() { return codes[recordOf(this, 'DOMException').name] ?? 0; }
  }
  constants(DOMException, '- INDEX_SIZE_ERR DOMSTRING_SIZE_ERR HIERARCHY_REQUEST_ERR WRONG_DOCUMENT_ERR INVALID_CHARACTER_ERR '
    + 'NO_DATA_ALLOWED_ERR NO_MODIFICATION_ALLOWED_ERR NOT_FOUND_ERR NOT_SUPPORTED_ERR INUSE_ATTRIBUTE_ERR INVALID_STATE_ERR '
    + 'SYNTAX_ERR INVALID_MODIFICATION_ERR NAMESPACE_ERR INVALID_ACCESS_ERR VALIDATION_ERR TYPE_MISMATCH_ERR SECURITY_ERR '
    + 'NETWORK_ERR ABORT_ERR URL_MISMATCH_ERR QUOTA_EXCEEDED_ERR TIMEOUT_ERR INVALID_NODE_TYPE_ERR DATA_CLONE_ERR');
  tag(DOMException);
  expose('DOMException', DOMException);

  // ----- events -----

  let internals;
  // Events from `createEvent` that `initEvent` has not been called for.
  let blankEvents = null;
  const trustedProperty = { __proto__: null, enumerable: true, configurable: false, get: undefined };
  class Event {
    static { trustedProperty.get = function () { return this.#trusted; }; }
    #type; #bubbles; #cancelable; #composed; #init;
    #target = null; #current = null; #phase = 0; #path = null;
    #prevented = false; #stop = false; #stopNow = false; #passive = false;
    #trusted = false; #time = native.now();
    // The run in which it is dispatched, or 0.
    #run = 0;
    constructor(type, init = undefined) {
      if (arguments.length === 0) throw new TypeError('1 argument required, but only 0 present');
      defineProperty(this, 'isTrusted', trustedProperty);
      this.#type = `${type}`;
      this.#bubbles = !!init?.bubbles;
      this.#cancelable = !!init?.cancelable;
      this.#composed = !!init?.composed;
      this.#init = init;
    }
    get type() { return this.#type; }
    get target() { return this.#target; }
    get srcElement() { return this.#target; }
    // Whether it is being dispatched.
    #busy() {
      if (this.#run !== 0 && this.#run !== run()) internals.end(this);
      return this.#run !== 0;
    }
    get currentTarget() { return this.#busy() ? this.#current : null; }
    get eventPhase() { return this.#busy() ? this.#phase : 0; }
    get bubbles() { return this.#bubbles; }
    get cancelable() { return this.#cancelable; }
    get composed() { return this.#composed; }
    get defaultPrevented() { return this.#prevented; }
    get timeStamp() { return this.#time; }
    get returnValue() { return !this.#prevented; }
    set returnValue(v) { if (!v) this.preventDefault(); }
    get cancelBubble() {
      this.#busy();
      return this.#stop;
    }
    set cancelBubble(v) { if (v) this.#stop = true; }
    preventDefault() { if (this.#cancelable && !this.#passive) this.#prevented = true; }
    stopPropagation() { this.#stop = true; }
    stopImmediatePropagation() { this.#stop = this.#stopNow = true; }
    composedPath() {
      const path = this.#path;
      if (!this.#busy()) return [];
      // Around shadow trees, more is known than the nodes with listeners.
      const plain = isArray(path);
      const nodes = plain ? path : path.nodes;
      const list = rare(5).composedPath(plain ? path[0] : path.origin, this.#composed,
        plain ? null : path.related, this.#current === window ? document : this.#current);
      if (list === undefined) return listSlice(nodes);
      if (nodes[nodes.length - 1] === window) listPush(list, window);
      return list;
    }
    initEvent(type, bubbles = false, cancelable = false) {
      if (arguments.length === 0) throw new TypeError('1 argument required, but only 0 present');
      if (this.#busy()) return;
      if (blankEvents !== null) blankEvents.delete(this);
      this.#trusted = false;
      this.#type = `${type}`;
      this.#target = null;
      this.#stop = this.#stopNow = false;
      this.#bubbles = !!bubbles;
      this.#cancelable = !!cancelable;
      this.#prevented = false;
    }
    static {
      internals = {
        // As for `native`: parts of it come later, or never.
        __proto__: null,
        computedNames,
        // What this document makes of a text that has no trusted type.
        admitted(kind, text, sink) {
          if (!needsTypes()) return text;
          the('trustedTypes');
          return internals.judged(kind, text, sink);
        },
        uninitialized(event, ask) {
          if (ask) return blankEvents !== null && blankEvents.has(event);
          (blankEvents ??= new WeakSet()).add(event);
        },
        is: (e) => typeof e === 'object' && e !== null && #type in e,
        busy: (e) => e.#busy(),
        recordData: (object) => recordsByObject?.get(object),
        eventTarget: (e) => e.#target,
        toggleSource(e) {
          const source = e.#init?.source;
          if (source == null) return null;
          return native.retarget(source, e.#current != null && isNode(e.#current) ? e.#current : document) ?? null;
        },
        eventType: (e) => e.#type,
        field: (e, name) => e.#init?.[name],
        setFields(e, fields) { e.#init = fields; },
        begin(e, target, path, trusted) {
          e.#busy();
          e.#run = run();
          e.#target = target;
          e.#path = path;
          e.#trusted = trusted;
        },
        at(e, current, phase) { e.#current = current; e.#phase = phase; },
        // Around shadow trees, each listener sees targets it may know about.
        seen(e, target, related) {
          e.#target = target;
          if (e.#init?.relatedTarget && e.#init.relatedTarget !== related) {
            e.#init = create(e.#init, { relatedTarget: { value: related } });
          }
        },
        passive(e, on) { e.#passive = on; },
        stopped: (e) => e.#stop,
        stoppedNow: (e) => e.#stopNow,
        end(e) {
          e.#current = e.#path = null;
          e.#phase = e.#run = 0;
          e.#stop = e.#stopNow = false;
          return !e.#prevented;
        },
      };
    }
  }
  tag(Event);
  for (const { 0: name, 1: value } of each([['NONE', 0], ['CAPTURING_PHASE', 1], ['AT_TARGET', 2], ['BUBBLING_PHASE', 3]])) {
    defineProperty(Event, name, { value, enumerable: true });
    defineProperty(Event.prototype, name, { value, enumerable: true });
  }
  // An event class whose fields come from the init dictionary.
  const eventClass = (name, parent, fields) => {
    const mouse = name === 'MouseEvent' || name === 'PointerEvent' || name === 'WheelEvent';
    let check;
    const cls = name === 'TouchEvent' ? class TouchEvent extends parent {
      constructor(type, init = undefined) {
        need(arguments, 1);
        super(type, init);
        const touches = (list) => {
          const items = [];
          if (list !== undefined) for (const t of each(pageSequence(list))) {
            recordOf(t, 'Touch');
            listPush(items, t);
          }
          return freeze(asList('TouchList', items));
        };
        internals.setFields(this, {
          touches: touches(init?.touches), targetTouches: touches(init?.targetTouches),
          changedTouches: touches(init?.changedTouches), view: init?.view ?? null, detail: init?.detail | 0,
          ctrlKey: !!init?.ctrlKey, shiftKey: !!init?.shiftKey, altKey: !!init?.altKey, metaKey: !!init?.metaKey,
        });
      }
    } : mouse ? { [name]: class extends parent {
      #brand;
      static {
        check = (e) => {
          if (e === null || typeof e !== 'object' || !(#brand in e)) badReceiver();
        };
      }
    } }[name] : { [name]: class extends parent {} }[name];
    for (const key of each(ownKeys(fields))) {
      const fallback = fields[key];
      const d = getOwnPropertyDescriptor({
        get [key]() {
          if (check) check(this);
          return internals.field(this, key) ?? fallback;
        },
      }, key);
      d.enumerable = false;
      defineProperty(cls.prototype, key, setPrototypeOf(d, null));
    }
    if (mouse) {
      const member = (key, read) => {
        const d = getOwnPropertyDescriptor({ get [key]() { check(this); return read(this); } }, key);
        d.enumerable = false;
        defineProperty(cls.prototype, key, setPrototypeOf(d, null));
      };
      if (name === 'MouseEvent') {
        const from = (e) => internals.eventType(e) === 'mouseover' || internals.eventType(e) === 'mouseenter';
        member('fromElement', (e) => from(e) ? internals.field(e, 'relatedTarget') ?? null : internals.eventTarget(e));
        member('toElement', (e) => from(e) ? internals.eventTarget(e) : internals.field(e, 'relatedTarget') ?? null);
        member('layerX', (e) => Math.floor(internals.field(e, 'offsetX') ?? internals.field(e, 'clientX') ?? 0));
        member('layerY', (e) => Math.floor(internals.field(e, 'offsetY') ?? internals.field(e, 'clientY') ?? 0));
      } else if (name === 'WheelEvent') {
        const delta = (e, key) => -(internals.field(e, key) ?? 0) | 0;
        member('wheelDeltaX', (e) => delta(e, 'deltaX'));
        member('wheelDeltaY', (e) => delta(e, 'deltaY'));
        member('wheelDelta', (e) => delta(e, 'deltaY') || delta(e, 'deltaX'));
      }
    }
    defineProperty(cls, 'length', { value: 1 });
    tag(cls, name);
    return cls;
  };
  const CustomEvent = eventClass('CustomEvent', Event, { detail: null });
  define(CustomEvent.prototype, {
    initCustomEvent(type, bubbles = false, cancelable = false, detail = null) {
      need(arguments, 1);
      this.initEvent(type, bubbles, cancelable);
      internals.setFields(this, { detail });
    },
  });
  expose('Event', Event);
  expose('CustomEvent', CustomEvent);
  // Methods of some of them.
  const modifierState = {
    getModifierState(key) {
      return { Control: this.ctrlKey, Shift: this.shiftKey, Alt: this.altKey, Meta: this.metaKey }[key] === true;
    },
  };
  const eventMembers = {
    __proto__: null,
    UIEvent: {
      initUIEvent(type, bubbles, cancelable, view = null, detail = 0) {
        this.initEvent(type, bubbles, cancelable);
        internals.setFields(this, { view, detail });
      },
    },
    MouseEvent: {
      ...modifierState,
      initMouseEvent(type, bubbles, cancelable, view = null, detail = 0, screenX = 0, screenY = 0, clientX = 0, clientY = 0,
        ctrlKey = false, altKey = false, shiftKey = false, metaKey = false, button = 0, relatedTarget = null) {
        this.initEvent(type, bubbles, cancelable);
        internals.setFields(this, { view, detail, screenX, screenY, clientX, clientY, x: clientX, y: clientY,
          ctrlKey, altKey, shiftKey, metaKey, button, relatedTarget });
      },
    },
    MessageEvent: {
      initMessageEvent(type, bubbles, cancelable, data = null, origin = '', lastEventId = '', source = null, ports = []) {
        this.initEvent(type, bubbles, cancelable);
        internals.setFields(this, { data, origin, lastEventId, source, ports });
      },
    },
    KeyboardEvent: {
      ...modifierState,
      initKeyboardEvent(type, bubbles = false, cancelable = false, view = null, key = '', location = 0,
        ctrlKey = false, altKey = false, shiftKey = false, metaKey = false) {
        need(arguments, 1);
        if (internals.busy(this)) return;
        this.initEvent(type, bubbles, cancelable);
        internals.setFields(this, { view, key: `${key}`, location: location >>> 0,
          ctrlKey: !!ctrlKey, altKey: !!altKey, shiftKey: !!shiftKey, metaKey: !!metaKey });
      },
    },
    ToggleEvent: { get source() { return internals.toggleSource(this); } },
    CompositionEvent: {
      initCompositionEvent(type, bubbles = false, cancelable = false, view = null, data = '') {
        need(arguments, 1);
        if (internals.busy(this)) return;
        this.initEvent(type, bubbles, cancelable);
        internals.setFields(this, { view, data: `${data}` });
      },
    },
    TextEvent: {
      initTextEvent(type, bubbles = false, cancelable = false, view = null, data = '') {
        need(arguments, 1);
        if (internals.busy(this)) return;
        this.initEvent(type, bubbles, cancelable);
        internals.setFields(this, { view, data: `${data}` });
      },
    },
    StorageEvent: {
      initStorageEvent(type, bubbles = false, cancelable = false, key = null, oldValue = null,
        newValue = null, url = '', storageArea = null) {
        need(arguments, 1);
        if (internals.busy(this)) return;
        const nullable = (v) => v == null ? null : `${v}`;
        this.initEvent(type, bubbles, cancelable);
        internals.setFields(this, { key: nullable(key), oldValue: nullable(oldValue), newValue: nullable(newValue),
          url: `${url}`, storageArea });
      },
    },
    PointerEvent: { getCoalescedEvents() { return []; }, getPredictedEvents() { return []; } },
    InputEvent: { getTargetRanges() { return internals.targetRanges?.(this) ?? []; } },
  };
  // Name -> parent and fields.
  let eventTable;
  const makeEventTable = () => {
    const modifiers = { ctrlKey: false, shiftKey: false, altKey: false, metaKey: false };
    const mouse = {
      ...modifiers, screenX: 0, screenY: 0, clientX: 0, clientY: 0, pageX: 0, pageY: 0, x: 0, y: 0,
      offsetX: 0, offsetY: 0, movementX: 0, movementY: 0, button: 0, buttons: 0, relatedTarget: null,
    };
    const key = {
      ...modifiers, key: '', code: '', location: 0, repeat: false, isComposing: false, charCode: 0,
      keyCode: 0,
    };
    const pointer = {
      pointerId: 0, width: 1, height: 1, pressure: 0, tiltX: 0, tiltY: 0, pointerType: '',
      isPrimary: false, azimuthAngle: 0, altitudeAngle: Math.PI / 2, tangentialPressure: 0, twist: 0, persistentDeviceId: 0,
    };
    return {
      UIEvent: ['Event', { view: null, detail: 0, which: 0 }],
      MouseEvent: ['UIEvent', mouse],
      PointerEvent: ['MouseEvent', pointer],
      WheelEvent: ['MouseEvent', { deltaX: 0, deltaY: 0, deltaZ: 0, deltaMode: 0, momentum: false }],
      DragEvent: ['MouseEvent', { dataTransfer: null }],
      KeyboardEvent: ['UIEvent', key],
      FocusEvent: ['UIEvent', { relatedTarget: null }],
      InputEvent: ['UIEvent', { data: null, inputType: '', isComposing: false, dataTransfer: null }],
      CompositionEvent: ['UIEvent', { data: '' }],
      TextEvent: ['UIEvent', { data: '' }],
      TouchEvent: ['UIEvent', { ...modifiers, touches: [], targetTouches: [], changedTouches: [] }],
      AnimationEvent: ['Event', { animationName: '', elapsedTime: 0, pseudoElement: '', animation: null }],
      TransitionEvent: ['Event', { propertyName: '', elapsedTime: 0, pseudoElement: '', animation: null }],
      ClipboardEvent: ['Event', { clipboardData: null }],
      ProgressEvent: ['Event', { lengthComputable: false, loaded: 0, total: 0 }],
      MessageEvent: ['Event', { data: null, origin: '', lastEventId: '', source: null, ports: [] }],
      ErrorEvent: ['Event', { message: '', filename: '', lineno: 0, colno: 0, error: null }],
      PromiseRejectionEvent: ['Event', { promise: null, reason: undefined }],
      PopStateEvent: ['Event', { state: null, hasUAVisualTransition: false }],
      HashChangeEvent: ['Event', { oldURL: '', newURL: '' }],
      PageTransitionEvent: ['Event', { persisted: false }],
      StorageEvent: ['Event', { key: null, oldValue: null, newValue: null, url: '', storageArea: null }],
      SubmitEvent: ['Event', { submitter: null }],
      FormDataEvent: ['Event', { formData: null }],
      CommandEvent: ['Event', { command: '', source: null }],
      ToggleEvent: ['Event', { oldState: '', newState: '' }],
      IDBVersionChangeEvent: ['Event', { oldVersion: 0, newVersion: null }],
      CloseEvent: ['Event', { wasClean: false, code: 0, reason: '' }],
      MediaQueryListEvent: ['Event', { media: '', matches: false }],
      BeforeUnloadEvent: ['Event', {}],
      SecurityPolicyViolationEvent: ['Event', {
        documentURI: '', referrer: '', blockedURI: '', violatedDirective: '', effectiveDirective: '', originalPolicy: '',
        sourceFile: '', sample: '', disposition: 'enforce', statusCode: 0, lineNumber: 0, columnNumber: 0,
      }],
    };
  };
  values.Event = Event;
  values.CustomEvent = CustomEvent;
  lazy('UIEvent MouseEvent PointerEvent WheelEvent DragEvent KeyboardEvent FocusEvent '
    + 'InputEvent CompositionEvent TextEvent TouchEvent AnimationEvent TransitionEvent ClipboardEvent '
    + 'ProgressEvent MessageEvent ErrorEvent PromiseRejectionEvent PopStateEvent '
    + 'HashChangeEvent PageTransitionEvent StorageEvent SubmitEvent FormDataEvent ToggleEvent '
    + 'CloseEvent MediaQueryListEvent BeforeUnloadEvent SecurityPolicyViolationEvent IDBVersionChangeEvent CommandEvent', (name) => {
    const { 0: parent, 1: fields } = (eventTable ??= makeEventTable())[name];
    const cls = eventClass(name, the(parent), fields);
    if (eventMembers[name] !== undefined) define(cls.prototype, eventMembers[name]);
    if (name === 'WheelEvent') constants(cls, 'DOM_DELTA_PIXEL DOM_DELTA_LINE DOM_DELTA_PAGE');
    if (name === 'KeyboardEvent') constants(cls, 'DOM_KEY_LOCATION_STANDARD DOM_KEY_LOCATION_LEFT DOM_KEY_LOCATION_RIGHT DOM_KEY_LOCATION_NUMPAD');
    return cls;
  });

  // Listener lists, by target and type. Entries live exactly as long as their
  // target, and cycles between a node and its listeners stay collectable.
  // `let`: documents of one origin share them, see `prelude_frames.js`.
  let registry = new WeakMap();

  // `onclick` and friends: target -> type -> { value, source, entry }. A
  // handler is an entry of the listener list, so it keeps its place there.
  let handlers = new WeakMap();
  // Events that `<body onload=...>` hears on behalf of the window.
  const windowEvents = new Set(each(native.handlerNames(1).split(' ')));

  // The types that someone listens to, for the browser: 1 if none of them can
  // prevent anything, else 2.
  let heard = create(null);
  const hear = (type, passive) => {
    heard[type] = passive ? 1 : 2;
    native.listened(0, type, !passive);
    if (type === 'deviceorientation' || type === 'deviceorientationabsolute' || type === 'devicemotion') internals.noSensor?.(type);
    if (type === 'gamepadconnected' || type === 'gamepaddisconnected') internals.watchPads?.();
  };
  // Listeners for these are passive at the root unless they say otherwise.
  const passiveTypes = { __proto__: null, wheel: true, mousewheel: true, touchstart: true, touchmove: true };
  const isRoot = (target) => target === window || target === document || target === document.body
    || target === document.documentElement;

  // The attribute for a type. Always the same string object, one that V8 has
  // in its table of names, as native code finds those without reading them.
  const onNames = create(null);
  let onCount = 0;
  const onName = (type) => {
    const known = onNames[type];
    if (known !== undefined) return known;
    const { 0: name } = ownKeys({ ['on' + type]: 0 });
    if (onCount < 200) {
      onCount++;
      onNames[type] = name;
    }
    return name;
  };
  // One without a namespace, whatever else has such a name.
  const getAttribute = Element.prototype['own attribute'];
  const setOwn = Element.prototype['set own attribute'];
  delete Element.prototype['own attribute'];
  delete Element.prototype['set own attribute'];
  // What an element does goes by these, and not by what a page has put in the
  // place of the methods.
  const ownAttr = (element, name) => apply(getAttribute, element, [name]);
  const putAttr = (element, name, value) => { apply(setOwn, element, [name, value]); };
  const dropAttr = (element, name) => { if (ownAttr(element, name) !== null) native.attributeNS(element, null, name, 2); };
  const flipAttr = (element, name, on) => {
    if (!on) dropAttr(element, name);
    else if (ownAttr(element, name) === null) putAttr(element, name, '');
  };
  // Whether a handler for the window belongs to an element: 1 if the window has
  // it, 2 if nobody does, as the document has no window.
  const ownerOfNode = getOwnPropertyDescriptor(Node.prototype, 'ownerDocument').get;
  onName.standsFor = (target, type) => {
    if (!windowEvents.has(type) || target === window || !(target instanceof HTMLElement)) return 0;
    const localName = apply(localNameOf, target, []);
    if (localName !== 'body' && localName !== 'frameset') return 0;
    return apply(ownerOfNode, target, []) === document ? 1 : 2;
  };

  // Notes in an object of the prelude which document has asked for a callback, if
  // that is not evident: see `asker` in `frames.rs`. Who it was is where no
  // script can read or write it, and `answerFor` gets the object.
  const noteAsker = (callback, noted) => {
    // Most often there is nothing to note.
    if (native.asker(callback) && native.asker(callback, noted)) defineProperty(noted, 'asked', { __proto__: null, value: true, writable: false, configurable: false });
  };
  // A list of listeners with one more. It stays the same list: who goes through
  // it looks at no more than there were at the start.
  const withLast = (list, l) => {
    if (list === undefined) return [l];
    listPush(list, l);
    return list;
  };
  const handlerOf = (target, type) => handlers.get(target)?.[type];
  const setHandler = (target, type, value, source) => {
    let all = handlers.get(target);
    if (all === undefined) handlers.set(target, (all = create(null)));
    let h = all[type];
    const fresh = { value: null, source, entry: null, asked: false };
    if (typeof value === 'function' || (typeof value === 'object' && value)) {
      fresh.value = value;
      noteAsker(value, fresh);
    }
    // Who has asked for a handler never changes. For another, there is another
    // object.
    if (h === undefined || h.asked || fresh.asked) {
      if (h !== undefined && h.entry !== null) {
        fresh.entry = h.entry;
        h.entry.callback = fresh;
      }
      h = all[type] = fresh;
    } else {
      h.value = fresh.value;
      h.source = source;
    }
    if (h.value === null) {
      if (h.entry !== null) unlisten(target, type, h.entry);
      h.entry = null;
    } else if (h.entry === null) {
      const passive = passiveTypes[type] === true && isRoot(target);
      if (!(heard[type] >= (passive ? 1 : 2))) hear(type, passive);
      h.entry = { callback: h, handler: true, asked: false, capture: false, once: false, passive, removed: false };
      let lists = registry.get(target);
      if (lists === undefined) registry.set(target, (lists = create(null)));
      lists[type] = withLast(lists[type], h.entry);
    }
  };
  // The attribute behind a handler, or null.
  const handlerSource = (target, type) => {
    if (target === window) {
      if (!windowEvents.has(type)) return null;
      const told = onName.told[type];
      if (told !== undefined) return told;
      const { body } = document;
      return body ? apply(getAttribute, body, [onName(type)]) : null;
    }
    if (!(target instanceof Element)) return null;
    const source = apply(getAttribute, target, [onName(type)]);
    return source !== null && onName.standsFor(target, type) > 0 ? null : source;
  };
  // The last that script has set such an attribute of a `<body>` to, be it in
  // the document or not, by type; null if it was taken away.
  onName.told = create(null);
  onName.tell = (element, type) => {
    if (onName.standsFor(element, type) !== 1) return;
    const source = onName.told[type] = apply(getAttribute, element, [onName(type)]);
    const h = handlerOf(window, type);
    if (h === undefined) return;
    if (source === null) setHandler(window, type, null, null);
    // To be compiled again, also if it is the same.
    else h.source = null;
  };
  // Compiles an `onclick="..."` attribute that is new or has changed.
  const syncHandler = (target, type) => {
    const source = handlerSource(target, type);
    if (source === (handlerOf(target, type)?.source ?? null)) return;
    let f = null;
    if (source !== null) {
      try {
        // Null if the content security policy forbids it.
        f = native.handler(target, type, source, target === window ? null : target.form);
        // Not in a document without a window, but perhaps later in another.
        if (f === undefined) return handlerOf(target, type) && setHandler(target, type, null, null);
      } catch (e) {
        f = null;
        native.report(e);
      }
    }
    setHandler(target, type, f, source);
  };
  const callHandler = (value, event, target) => {
    if (typeof value !== 'function') return value.handleEvent?.(event);
    if (target === window && event.type === 'error' && typeof event.message === 'string') {
      const { message, filename, lineno, colno, error } = event;
      if (apply(value, target, [message, filename, lineno, colno, error]) === true) event.preventDefault();
    } else {
      const result = apply(value, target, [event]);
      // What `onbeforeunload` returns is the reason to stay.
      if (event.type === 'beforeunload' ? result !== undefined && result !== null : result === false) event.preventDefault();
    }
  };

  // How many listeners have thrown.
  let thrown = 0;
  // `on` is the attribute for the type if the target is a node or the window.
  const invoke = (event, target, type, capture, I, on) => {
    let list = registry.get(target)?.[type];
    if (!capture) {
      // Most targets on the way have neither listeners nor the attribute.
      if (list === undefined && on !== null
        && (target === window ? !windowEvents.has(type)
          : target.nodeType !== 1 || apply(getAttribute, target, [on]) === null)) return;
      syncHandler(target, type);
      list = registry.get(target)?.[type];
    }
    if (list === undefined) return;
    // To remove one replaces `list`, to add one makes it longer.
    const { length } = list;
    for (let i = 0; i < length; i++) {
      const l = list[i];
      if (l.removed || l.capture !== capture) continue;
      if (l.once) unlisten(target, type, l);
      I.passive(event, l.passive);
      const cb = l.callback;
      // The document that has asked for the call answers, if it is not evident.
      const noted = l.handler ? cb : l;
      const { asked } = noted;
      if (asked) native.answerFor(noted);
      try {
        if (l.handler) callHandler(cb.value, event, target);
        else if (typeof cb === 'function') apply(cb, target, [event]);
        else cb.handleEvent(event);
      } catch (e) {
        thrown++;
        native.report(e);
      }
      if (asked) native.answerFor();
      I.passive(event, false);
      if (I.stoppedNow(event)) return;
    }
  };
  // All listeners and handlers of a target go.
  const forgetListeners = (target) => {
    const lists = registry.get(target);
    for (const type in lists) for (let i = 0, list = lists[type]; i < list.length; i++) list[i].removed = true;
    registry.delete(target);
    handlers.delete(target);
  };
  // The handler of an attribute goes for good, though the attribute stays: it is
  // known as one without a function until another text is set.
  forgetListeners.attribute = (target, type) => {
    let all = handlers.get(target);
    if (all === undefined) handlers.set(target, (all = create(null)));
    all[type] = { value: null, source: apply(getAttribute, target, [onName(type)]), entry: null, asked: false };
  };
  const unlisten = (target, type, l) => {
    l.removed = true;
    const lists = registry.get(target);
    const list = lists[type];
    if (list.length === 1 && list[0] === l) {
      delete lists[type];
      return;
    }
    const at = listIndexOf(list, l);
    if (at < 0) return;
    const rest = copyOf(list);
    for (let i = at + 1; i < rest.length; i++) rest[i - 1] = rest[i];
    listPop(rest);
    lists[type] = rest;
  };

  // An interrupt or a full heap ends all script at once, without any `finally`.
  // So what says that something is at work says in which run: the marks of one
  // are over with it. This is the number of the present one, never 0. The
  // browser counts, as script that did so could be stopped once more.
  let runs = null;
  const run = () => (runs ??= native.runs())[0];
  // A list or set of what is at work.
  const atWork = (make) => {
    let since = 0;
    let held;
    return () => {
      if (since !== run()) {
        held = make();
        since = run();
      }
      return held;
    };
  };

  // Whether this document wants trusted types where text becomes script. Only
  // the browser knows. Here is no copy of it, as script can be stopped between
  // any two steps, and what is out of date would let text through.
  const needsTypes = () => rare(8).typesLevel() !== 0;
  // The text to use of a value, or the value if nobody minds.
  const typed = (kind, value, sink) => {
    if (!needsTypes()) return value;
    the('trustedTypes');
    return internals.compliant(kind, value, sink);
  };

  // The event that is being dispatched, as `window.event` has it.
  let present;
  let presentSince = 0;
  const presentEvent = () => (presentSince !== 0 && presentSince === run() ? present : undefined);
  const setPresent = (event) => {
    present = event;
    presentSince = event === undefined ? 0 : run();
  };

  // A function of the page that is called later, in the name of the document
  // that has asked for it if that is not evident: see `asker`. What is asked
  // about may be the object that has the function.
  const forLater = (f, about = f) => {
    if (!native.asker(about)) return f;
    const noted = { asked: false };
    noteAsker(about, noted);
    if (!noted.asked) return f;
    return function () {
      native.answerFor(noted);
      try {
        return apply(f, this, arguments);
      } finally {
        native.answerFor();
      }
    };
  };
  // The same for a method that an object of the page may have.
  const methodOf = (object, name) => {
    const f = object?.[name];
    return f === undefined || f === null ? undefined : forLater(f);
  };

  // `I` are the internals of the document that has made the event.
  // `around` is the way to the root for a target that is no node but has one.
  // HTML's legacy target override changes what listeners see, not the path.
  const dispatch = (target, event, trusted, I = internals, around = undefined, targetOverride = target) => {
    const type = event.type;
    if (trusted && type === 'input' && target instanceof Element) userEdited.add(target);
    const name = onName(type);
    let nodes = native.eventPath(target, name);
    if (nodes === false) {
      nodes = dispatchAround(target, event, trusted, I);
      if (typeof nodes === 'boolean') return nodes;
    }
    const path = nodes ?? around ?? [target];
    const on = nodes === undefined ? null : name;
    // The window sees every event of the document except `load`. After a
    // document, `eventPath` leaves a place for it, which is `undefined`.
    if (nodes !== undefined) {
      const end = nodes.length - 1;
      const free = nodes[end] === undefined;
      const last = free ? nodes[end - 1] : nodes[end];
      const global = type === 'load' ? null : last === document ? window : last?.nodeType === 9 ? native.globalOf(last) : null;
      if (free) {
        if (global) nodes[end] = global;
        else nodes.length = end;
      } else if (global) listPush(nodes, global);
    }
    I.begin(event, targetOverride, path, trusted);
    const outer = presentEvent();
    setPresent(event);
    for (let i = path.length - 1; i > 0 && !I.stopped(event); i--) {
      I.at(event, path[i], 1);
      invoke(event, path[i], type, true, I, on);
    }
    for (let i = 0; i < path.length && !I.stopped(event); i++) {
      if (i > 0 && !event.bubbles) break;
      I.at(event, path[i], i ? 3 : 2);
      if (i === 0) {
        invoke(event, target, type, true, I, on);
        if (I.stopped(event)) break;
      }
      invoke(event, path[i], type, false, I, on);
    }
    setPresent(outer);
    return I.end(event);
  };

  // In a document with shadow roots: does it, or returns the path if all nodes
  // on it see the same targets.
  const dispatchAround = (target, event, trusted, I) => {
    const type = event.type;
    const related = I.field(event, 'relatedTarget') ?? null;
    const found = native.composedEvent(target, onName(type), event.composed, related);
    if (found === null) return !event.defaultPrevented;
    if (found[0] === target) return found;
    const { 0: nodes, 1: targets, 2: relateds, 3: atTarget, 4: clear } = found;
    let last = nodes.length - 1;
    if (type !== 'load' && nodes[last] === document) {
      nodes[last + 1] = window;
      targets[last + 1] = targets[last];
      relateds[last + 1] = relateds[last];
      atTarget[last + 1] = false;
      last++;
    }
    I.begin(event, target, { nodes, origin: target, related }, trusted);
    const outer = presentEvent();
    setPresent(event);
    for (const capture of each([true, false])) {
      for (let n = 0; n <= last && !I.stopped(event); n++) {
        const i = capture ? last - n : n;
        if (!capture && !atTarget[i] && !event.bubbles) continue;
        I.at(event, nodes[i], atTarget[i] ? 2 : capture ? 1 : 3);
        I.seen(event, targets[i], relateds[i]);
        invoke(event, nodes[i], type, capture, I, null);
      }
    }
    setPresent(outer);
    I.seen(event, clear ? null : targets[last], clear ? null : relateds[last]);
    return I.end(event);
  };

  define(EventTarget.prototype, {
    addEventListener(type, callback, options = undefined) {
      if (arguments.length < 2) need(arguments, 2);
      const target = this ?? window;
      type = `${type}`;
      const absent = callback === null || callback === undefined;
      if (!absent && typeof callback !== 'function' && typeof callback !== 'object') {
        throw new TypeError("parameter 2 is not of type 'Object'");
      }
      // Web IDL converts the inherited dictionary members first, even
      // when the listener is null or already registered.
      const o = (typeof options === 'object' && options !== null) || typeof options === 'function' ? options : null;
      const capture = o ? !!o.capture : !!options;
      const once = !!o?.once;
      const requestedPassive = o?.passive;
      const signal = o?.signal;
      if (absent || signal?.aborted) return;
      let lists = registry.get(target);
      if (lists === undefined) registry.set(target, (lists = create(null)));
      const list = lists[type];
      if (list !== undefined) {
        for (let i = 0; i < list.length; i++) if (list[i].callback === callback && list[i].capture === capture) return;
      }
      const passive = requestedPassive === undefined ? passiveTypes[type] === true && isRoot(target) : !!requestedPassive;
      if (!(heard[type] >= (passive ? 1 : 2))) hear(type, passive);
      const l = { callback, handler: false, asked: false, capture, once, passive, removed: false };
      noteAsker(callback, l);
      lists[type] = withLast(list, l);
      if (signal) {
        signal.addEventListener('abort', () => l.removed || unlisten(target, type, l), { once: true });
      }
    },
    removeEventListener(type, callback, options = undefined) {
      if (arguments.length < 2) need(arguments, 2);
      const target = this ?? window;
      type = `${type}`;
      const capture = (typeof options === 'object' && options !== null) || typeof options === 'function' ? !!options.capture : !!options;
      const list = registry.get(target)?.[type];
      if (list === undefined) return;
      for (let i = 0; i < list.length; i++) {
        const l = list[i];
        if (l.callback === callback && l.capture === capture) return unlisten(target, type, l);
      }
    },
    dispatchEvent(event) {
      const I = internals.is(event) ? internals : native.kinOf(0, event)?.internals;
      if (!I?.is(event)) throw new TypeError("parameter 1 is not of type 'Event'");
      if (I.busy(event) || I.uninitialized(event, true)) {
        throw new DOMException('the event is already being dispatched', 'InvalidStateError');
      }
      return dispatch(this ?? window, event, false, I, internals.idbPath?.(this));
    },
  });

  // `on*` properties. One accessor pair per event, shared by all targets.
  const handlerAccessor = (type, check) => ({
    __proto__: null,
    get() {
      if (check) check(this);
      const target = this ?? window;
      const place = onName.standsFor(target, type);
      if (place > 0) return place === 1 ? window['on' + type] : null;
      syncHandler(target, type);
      return handlerOf(target, type)?.value ?? null;
    },
    set(value) {
      if (check) check(this);
      const target = this ?? window;
      const place = onName.standsFor(target, type);
      if (place === 1) window['on' + type] = value;
      else if (place === 0) setHandler(target, type, value, handlerSource(target, type));
    },
    enumerable: true,
    configurable: true,
  });
  const defineHandlers = (targets, types, check) => {
    for (let type of each(types)) {
      type = copied(type);
      const accessor = handlerAccessor(type, check);
      for (const target of each(targets)) defineProperty(target, 'on' + type, accessor);
    }
  };
  {
    // In a block of its own, so that the list goes.
    const handlerNames = native.handlerNames().split(' ');
    defineHandlers([HTMLElement.prototype, SVGElement.prototype, Document.prototype, window], handlerNames);
    defineHandlers([window], listFilter([...each(windowEvents)], (type) => !handlerNames.includes(type)));
  }
  defineHandlers([Document.prototype], ['readystatechange', 'visibilitychange', 'pointerlockchange', 'pointerlockerror']);
  defineHandlers([Document.prototype, Element.prototype], ['fullscreenchange', 'fullscreenerror', 'webkitfullscreenchange', 'webkitfullscreenerror']);

  section('AbortSignal AbortController', () => {
    const signalKey = {};
    class AbortSignal extends EventTarget {
      #aborted = false; #reason; #steps;
      get aborted() { return this.#aborted; }
      get reason() { return this.#reason; }
      throwIfAborted() { if (this.#aborted) throw this.#reason; }
      constructor(key) {
        super();
        if (key !== signalKey) throw new TypeError('Illegal constructor');
      }
      static {
        internals.signal = () => new AbortSignal(signalKey);
        internals.checkAbort = (s) => { if (s.#aborted) throw s.#reason; };
        internals.onAbort = (s, step) => {
          if (s.#aborted) { step(s.#reason); return; }
          (s.#steps ??= new Set()).add(step);
          return () => s.#steps?.delete(step);
        };
        internals.abort = (s, reason) => {
          if (s.#aborted) return;
          s.#aborted = true;
          s.#reason = reason === undefined
            ? new DOMException('signal is aborted without reason', 'AbortError') : reason;
          const steps = s.#steps;
          s.#steps = undefined;
          if (steps) for (const step of each(steps)) step(s.#reason);
          dispatch(s, new Event('abort'), true);
        };
      }
      static abort(reason) {
        const s = internals.signal();
        internals.abort(s, reason);
        return s;
      }
      static timeout(ms) {
        need(arguments, 1);
        const s = internals.signal();
        setTimeout(() => internals.abort(s, new DOMException('signal timed out', 'TimeoutError')), ms);
        return s;
      }
      static any(signals) {
        const s = internals.signal();
        for (const other of each(pageSequence(signals))) {
          if (other.aborted) {
            internals.abort(s, other.reason);
            break;
          }
          internals.onAbort(other, (reason) => internals.abort(s, reason));
        }
        return s;
      }
    }
    class AbortController {
      #signal = internals.signal();
      get signal() { return this.#signal; }
      abort(reason) { internals.abort(this.#signal, reason); }
    }
    internals.anySignal = AbortSignal.any;
    tag(AbortSignal);
    tag(AbortController);
    defineHandlers([AbortSignal.prototype], ['abort']);
    return { AbortSignal, AbortController };
  });

  // ----- additions to the node interfaces -----

  for (const cls of each([EventTarget, Node, Document, DocumentFragment, DocumentType, CharacterData,
    Text, Comment, Element, HTMLElement, SVGElement, NodeList, HTMLCollection, HTMLAllCollection, ShadowRoot])) tag(cls);

  const kinds = {
    ELEMENT_NODE: 1, ATTRIBUTE_NODE: 2, TEXT_NODE: 3, CDATA_SECTION_NODE: 4,
    ENTITY_REFERENCE_NODE: 5, ENTITY_NODE: 6, PROCESSING_INSTRUCTION_NODE: 7, COMMENT_NODE: 8, DOCUMENT_NODE: 9,
    DOCUMENT_TYPE_NODE: 10, DOCUMENT_FRAGMENT_NODE: 11, NOTATION_NODE: 12,
  };
  for (const target of each([Node, Node.prototype])) {
    for (const name in kinds) defineProperty(target, name, { value: kinds[name], enumerable: true });
  }

  // What the constructors of objects that only the engine makes want to see.
  const only = {};
  const guard = (key) => {
    if (key !== only) throw new TypeError('Illegal constructor');
  };
  // What the constructor of a parent gets instead. A page can put a function of
  // its own in the place of a parent, so `only` never goes through `super()`,
  // nor to a class without a constructor. Whoever knows `heir` can make empty
  // objects of parents, and nothing else may depend on it.
  const heir = {};
  const guardHeir = (key) => {
    if (key !== heir) guard(key);
  };

  const A = Array.prototype;
  define(NodeList.prototype, {
    [Symbol.iterator]: A.values, values: A.values, keys: A.keys, entries: A.entries,
    forEach: A.forEach,
  });
  define(HTMLCollection.prototype, { [Symbol.iterator]: A.values });
  define(HTMLAllCollection.prototype, { [Symbol.iterator]: A.values });

  // Nodes and strings, as accepted by append() and friends, as one node.
  const gather = (items) => {
    const toNode = (x) => (isNode(x) ? x : document.createTextNode(x));
    if (items.length === 1) return toNode(items[0]);
    const fragment = document.createDocumentFragment();
    for (const item of each(items)) fragment.appendChild(toNode(item));
    return fragment;
  };
  const parentNode = {
    append(...items) { this.appendChild(gather(items)); },
    prepend(...items) { this.insertBefore(gather(items), this.firstChild); },
    replaceChildren(...items) {
      const node = items.length ? gather(items) : null;
      while (this.firstChild) this.removeChild(this.firstChild);
      if (node) this.appendChild(node);
    },
  };
  for (const cls of each([Document, DocumentFragment, Element])) define(cls.prototype, parentNode);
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
  for (const cls of each([CharacterData, Element, DocumentType])) define(cls.prototype, childNode);

  section('DOMTokenList', () => {
    const SPACE = /[\t\n\f\r ]/;
    const token = (t) => {
      t = `${t}`;
      if (t === '') throw new DOMException('the token must not be empty', 'SyntaxError');
      if (SPACE.test(t)) {
        throw new DOMException('the token must not contain whitespace', 'InvalidCharacterError');
      }
      return t;
    };
    class DOMTokenList {
      #element;
      constructor(key = undefined, element = undefined) { guard(key); this.#element = element; }
      get value() { return ownAttr(this.#element, 'class') ?? ''; }
      set value(v) { putAttr(this.#element, 'class', v); }
      supports(token) { need(arguments, 1); throw new TypeError('no tokens are known to be supported'); }
      #tokens() { return [...each(new Set(each(listFilter(this.value.split(/[\t\n\f\r ]+/), Boolean))))]; }
      get length() { return this.#tokens().length; }
      item(i) { need(arguments, 1); return this.#tokens()[i >>> 0] ?? null; }
      contains(t) { need(arguments, 1); return native.classToken(this.#element, typeof t === 'string' ? t : `${t}`, 0); }
      // No token is taken if one of them is wrong.
      #each(tokens, what) {
        for (let i = 0; i < tokens.length; i++) tokens[i] = token(tokens[i]);
        for (let i = 0; i < tokens.length; i++) native.classToken(this.#element, tokens[i], what);
      }
      add(...tokens) { this.#each(tokens, 1); }
      remove(...tokens) { this.#each(tokens, 2); }
      toggle(t, force = undefined) {
        need(arguments, 1);
        t = token(t);
        // 3 flips the token and tells which way it went.
        if (force === undefined) return native.classToken(this.#element, t, 3);
        const want = !!force;
        if (native.classToken(this.#element, t, 0) !== want) native.classToken(this.#element, t, want ? 1 : 2);
        return want;
      }
      replace(a, b) {
        need(arguments, 2);
        a = token(a);
        b = token(b);
        const tokens = this.#tokens();
        const i = tokens.indexOf(a);
        if (i < 0) return false;
        tokens[i] = b;
        this.value = [...each(new Set(each(tokens)))].join(' ');
        return true;
      }
      toString() { return this.#element && this.value; }
      forEach(f, self = undefined) { listEach(this.#tokens(), (t, i) => apply(f, self, [t, i, this])); }
      keys() { return this.#tokens().keys(); }
      entries() { return this.#tokens().entries(); }
      values() { return this.#tokens().values(); }
      [Symbol.iterator]() { return this.#tokens().values(); }
      static {
        // `classList[0]`: asked for what the list and its prototype lack.
        const at = /^(?:0|[1-9]\d{0,8})$/;
        setPrototypeOf(DOMTokenList.prototype, new Proxy(Object.prototype, {
          get: (target, key, list) => (typeof key === 'string' && at.test(key) && #element in list
            ? list.#tokens()[key] : target[key]),
        }));
      }
    }
    tag(DOMTokenList);
    return { DOMTokenList };
  });
  const tokenLists = new WeakMap();

  define(Element.prototype, {
    get classList() {
      let list = tokenLists.get(this);
      if (list === undefined) {
        list = new (the('DOMTokenList'))(only, this);
        tokenLists.set(this, list);
      }
      return list;
    },
    set classList(v) { putAttr(this, 'class', v); },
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
  // Elements with an id are readable as globals, unless a variable or an own
  // property has the name: that is why this sits on the prototype chain.
  const namedElement = (key) => {
    if (typeof key !== 'string' || key === '') return null;
    const frame = childOf(ownFrame, key);
    return frame ? viewOf(frame) : document.getElementById(key);
  };
  const windowProperties = new Proxy(create(EventTarget.prototype), {
    has: (target, key) => key in target || namedElement(key) !== null,
    get: (target, key, receiver) => key in target ? Reflect.get(target, key, receiver) : namedElement(key) ?? undefined,
  });
  Window.prototype = create(windowProperties, {
    constructor: { value: Window, configurable: true, writable: true },
  });
  tag(Window);
  setPrototypeOf(window, Window.prototype);
  expose('Window', Window);

  const URL_PARTS = ['href', 'protocol', 'username', 'password', 'host', 'hostname', 'port',
    'pathname', 'search', 'hash', 'origin'];
  let href = startUrl;
  let parts = {};
  const splitUrl = () => {
    const values = native.url(href) ?? ['about:blank', 'about:', '', '', '', '', '', 'blank', '', '', 'null'];
    listEach(URL_PARTS, (name, i) => { parts[name] = values[i]; });
  };
  splitUrl();
  // Returns whether the document may have that URL.
  const moveTo = (url) => {
    if (!native.setUrl(url)) return false;
    href = url;
    splitUrl();
    return true;
  };
  // Where in a URL what is for the browser alone begins, or -1: after `:~:` in
  // the fragment. Script does not get to see it, be it from the page or not.
  const directiveAt = (url) => {
    const at = apply(indexOf, url, ['#']);
    return at < 0 ? -1 : apply(indexOf, url, [':~:', at]);
  };
  const withoutDirective = (url) => {
    const at = directiveAt(url);
    return at < 0 ? url : apply(cut, url, [0, at]);
  };
  // Goes to another fragment of this document, for a script or the user.
  // Returns whether it did.
  const goToFragment = (url, replace, options = undefined) => {
    const at = directiveAt(url);
    const directive = at < 0 ? undefined : apply(cut, url, [at + 3]);
    url = withoutDirective(url);
    replace = replace || url === href;
    const type = replace ? 'replace' : 'push';
    const asked = internals.navigation;
    if (asked !== undefined && !asked.ask(type, url, { __proto__: null, ...options, same: true, hash: true })) return false;
    const old = href;
    const from = steps.list[steps.at];
    if (!moveTo(url)) return false;
    enter(url, replace, null, asked?.state(), true, directive);
    asked?.entered(type, from);
    dispatch(window, new (the('PopStateEvent'))('popstate', { state: null }), true);
    if (old !== url) native.task(() => dispatch(window, new (the('HashChangeEvent'))('hashchange', { oldURL: old, newURL: url }), true));
    return true;
  };
  // `kind`: 0 for a new entry in the history, 1 for none.
  // The rights and the base of references are those of the script that calls,
  // which may belong to another document.
  const navigate = (to, kind = 0) => {
    const url = native.resolveFor(`${to}`);
    const here = url !== null && (url !== href || directiveAt(url) >= 0) && apply(includes, url, ['#']) && beforeHash(url) === beforeHash(href);
    const code = url !== null && begins(url, 'javascript:');
    if (here || code) rare(8).maySteer();
    if (code) return rare(5).runUrl(url);
    if (url !== null && begins(url, 'file:') && !begins(href, 'file:')) {
      return native.log(4, `Not allowed to load local resource: ${url}`);
    }
    if (here) return void goToFragment(url, kind === 1);
    const asked = internals.navigation;
    if (asked !== undefined && url !== null
      && !asked.ask(kind === 1 ? 'replace' : 'push', withoutDirective(url), { same: false, hash: false })) return;
    if (url === null || !native.navigate(ownFrame, url, kind)) {
      native.log(3, `navigation from script is not supported yet: ${url ?? to}`);
    }
  };
  const reload = () => {
    const asked = internals.navigation;
    if (asked !== undefined && !asked.ask('reload', href)) return;
    if (!native.navigate(ownFrame, href, 2)) native.log(3, `navigation from script is not supported yet: ${href}`);
  };
  section('Location', () => {
    class Location {
      constructor(key) { guard(key); }
      toString() { return placeOf(this).parts.href; }
      assign(to) { placeOf(this).navigate(to); }
      replace(to) { placeOf(this).navigate(to, 1); }
      reload() { placeOf(this).reload(); }
      get ancestorOrigins() { return placeOf(this).ancestors; }
    }
    // The functions of one document work for the location of another.
    let ancestors;
    const own = {
      get parts() { return parts; }, navigate, reload,
      get ancestors() { return ancestors ??= asList('DOMStringList', ancestorOrigins()); },
    };
    const placeOf = (self) => {
      if (self === values.location) return own;
      const other = native.kinOf(0, self)?.placeOf(self);
      if (other === undefined) throw new TypeError('Illegal invocation');
      return other;
    };
    internals.placeOf = (self) => (self === values.location ? own : undefined);
    for (const name of each(URL_PARTS)) {
      if (name === 'username' || name === 'password') continue;
      defineProperty(Location.prototype, name, {
        get() { return placeOf(this).parts[name]; },
        set(value) {
          const place = placeOf(this);
          if (name === 'href') place.navigate(value);
          else if (name !== 'origin') place.navigate(native.urlSet(place.parts.href, name, `${value}`)?.[0] ?? '');
        },
        enumerable: true,
        configurable: true,
      });
    }
    tag(Location);
    const location = new Location(only);
    for (const key of each(Object.getOwnPropertyNames(Location.prototype))) {
      if (key === 'constructor') continue;
      const d = getOwnPropertyDescriptor(Location.prototype, key);
      d.configurable = false;
      if ('value' in d) d.writable = false;
      if (key === 'origin') d.set = undefined;
      defineProperty(location, key, d);
      delete Location.prototype[key];
    }
    // HTML Location exotic object, including its non-enumerable conversion hooks.
    defineProperty(location, 'valueOf', { __proto__: null, value: objectValueOf });
    defineProperty(location, Symbol.toPrimitive, { __proto__: null, value: undefined });
    return { Location, location };
  });
  const fixedLocation = { get: () => values.location ?? (the('Location'), values.location), set(v) { the('Location'); internals.placeOf(values.location).navigate(v); }, enumerable: true, configurable: true };
  defineProperty(window, 'location', fixedLocation);
  defineProperty(document, 'location', { get: fixedLocation.get, set: fixedLocation.set, enumerable: true });

  let historyState = null;
  // The entries of this document as `navigation` shows them: their number, URL
  // and a state of its own. The first has the URL that the document came with.
  let steps;
  const forgetSteps = () => { steps = { first: startUrl, list: [{ n: 0, url: null, state: undefined }], at: 0, last: 0 }; };
  forgetSteps();
  // There is another entry with what `history.state` is now, or instead of this
  // one.
  const enter = (url, replace, state, own, fragment = false, directive = undefined) => {
    const { list } = steps;
    const entry = { n: ++steps.last, url, state: own };
    if (replace) {
      entry.key = list[steps.at].key;
    } else {
      list.length = ++steps.at;
      if (steps.at === 100) {
        listShift(list);
        steps.at--;
      }
    }
    list[steps.at] = entry;
    historyState = state;
    rare(8).historyPush(url, replace, work().pack([state, entry.n], []).plain, fragment, directive);
  };
  // The host went to another entry of this document.
  const restored = (packed, url) => {
    const old = href;
    const n = packed === null ? 0 : packed[1];
    const { list } = steps;
    let at = 0;
    while (at < list.length && list[at].n !== n) at++;
    const from = list[steps.at];
    if (at < list.length) {
      if (internals.navigation !== undefined && at !== steps.at) internals.navigation.travel(list[at]);
      steps.at = at;
    } else {
      // Older than all that are known here.
      steps.list = [{ n, url, state: undefined }];
      steps.at = 0;
    }
    moveTo(url);
    const state = historyState = packed === null ? null : packed[0];
    if (from !== steps.list[steps.at]) internals.navigation?.entered('traverse', from);
    dispatch(window, new (the('PopStateEvent'))('popstate', { state }), true);
    if (href !== old && href.split('#')[0] === old.split('#')[0]) {
      dispatch(window, new (the('HashChangeEvent'))('hashchange', { oldURL: old, newURL: href }), true);
    }
  };
  section('History', () => {
    // The host has the entries. Without one that does, there is only that of
    // the page itself.
    class History {
      constructor(key) { guard(key); }
      get length() { return rare(8).historyLength() ?? steps.list.length; }
      get state() { return historyState; }
      scrollRestoration = 'auto';
      #change(state, url, replace) {
        const { clone } = work();
        const copy = clone(state, []).data;
        const text = url == null ? '' : `${url}`;
        const given = text === '' ? href : native.resolve(text);
        const to = given === null ? null : withoutDirective(given);
        const type = replace ? 'replace' : 'push';
        const asked = internals.navigation;
        const old = href;
        if (to === null || (to !== old && !moveTo(to))) {
          throw new DOMException('the document cannot have this URL', 'SecurityError');
        }
        const from = steps.list[steps.at];
        if (asked !== undefined) {
          // Now that it is known that the document may have the URL.
          moveTo(old);
          if (!asked.ask(type, to, { same: true })) return;
          moveTo(to);
        }
        enter(to, replace, copy, asked?.state());
        asked?.entered(type, from);
      }
      pushState(state, title, url) { need(arguments, 2); this.#change(state, url, false); }
      replaceState(state, title, url) { need(arguments, 2); this.#change(state, url, true); }
      back() { rare(8).historyGo(-1); }
      forward() { rare(8).historyGo(1); }
      go(delta) {
        if (delta | 0) rare(8).historyGo(delta | 0);
        else reload();
      }
    }
    tag(History);
    return { History };
  });

  const checkNavigator = (self) => { if (!self || self !== values.navigator) badReceiver(); };
  section('Navigator', () => {
    let plugins, mimeTypes;
    class Navigator {
      constructor(key = undefined) { guard(key); }
      get userAgent() { checkNavigator(this); return userAgent; }
      get appVersion() { checkNavigator(this); return begins(userAgent, 'Mozilla/') ? apply(cut, userAgent, [8]) : userAgent; }
      get appName() { checkNavigator(this); return 'Netscape'; }
      get appCodeName() { checkNavigator(this); return 'Mozilla'; }
      get product() { checkNavigator(this); return 'Gecko'; }
      // The fixed names that go with the system in the User-Agent, which says no more.
      get platform() {
        checkNavigator(this);
        if (apply(includes, userAgent, ['Macintosh'])) return 'MacIntel';
        if (apply(includes, userAgent, ['Windows'])) return 'Win32';
        return apply(includes, userAgent, ['Linux']) ? 'Linux x86_64' : '';
      }
      get vendor() { checkNavigator(this); return chromeMajor() === undefined ? '' : 'Google Inc.'; }
      get language() { checkNavigator(this); return languagesNow()[0]; }
      get languages() { checkNavigator(this); return languagesNow(); }
      get onLine() { checkNavigator(this); return native.online(); }
      get cookieEnabled() { checkNavigator(this); return true; }
      // Never the number of this computer. Pages that start as many workers get one, unless
      // the identity is one that is not seen with so few.
      get hardwareConcurrency() { checkNavigator(this); return chromeMajor() === undefined ? 1 : 8; }
      get maxTouchPoints() { checkNavigator(this); return 0; }
      get webdriver() { checkNavigator(this); return false; }
      get productSub() { checkNavigator(this); return '20030107'; }
      get vendorSub() { checkNavigator(this); return ''; }
      get doNotTrack() { checkNavigator(this); return null; }
      get plugins() { checkNavigator(this); return plugins ??= pdfPlugins().plugins; }
      get mimeTypes() { checkNavigator(this); return mimeTypes ??= pdfPlugins().mimeTypes; }
      get userActivation() { checkNavigator(this); the('UserActivation'); return values.userActivation; }
      get pdfViewerEnabled() { checkNavigator(this); return showsPdf; }
      javaEnabled() { return false; }
      get clipboard() { checkNavigator(this); the('Clipboard'); return internals.clipboard(); }
      get mediaSession() { checkNavigator(this); the('MediaSession'); return values.mediaSession; }
      get mediaCapabilities() { checkNavigator(this); the('MediaCapabilities'); return values.mediaCapabilities; }
      get locks() { checkNavigator(this); the('LockManager'); return values.lockManager; }
      get mediaDevices() { checkNavigator(this); the('MediaDevices'); return values.mediaDevices; }
      get geolocation() { checkNavigator(this); the('Geolocation'); return values.geolocation; }
      get wakeLock() { checkNavigator(this); the('WakeLock'); return values.wakeLock; }
      get permissions() { checkNavigator(this); the('Permissions'); return values.permissions; }
      get storage() { checkNavigator(this); the('StorageManager'); return values.storageManager; }
      canShare(data = undefined) { return sharing().fits(data); }
      share(data = undefined) { return sharing().share(data); }
      sendBeacon(url, data = null) { return net().beacon(url, data); }
      vibrate(pattern) { return false; }
    }
    tag(Navigator);
    if (services === 1) addServices(Navigator.prototype);
    if (credentialsEnabled) addSecureNavigator(Navigator.prototype);
    if (hasAgentData()) addAgentData(Navigator.prototype);
    return { Navigator };
  });

  lazy('history', () => new (the('History'))(only), true);
  lazy('navigator', () => new (the('Navigator'))(only), true);

  // With a clock of the host's, `Date` has to follow it. A proxy still looks
  // like a native function, and all objects keep their prototype.
  const followClock = () => {
    if (native.unixTime() === undefined) return;
    const Real = window.Date;
    const now = { now() { return native.unixTime(); } }.now;
    define(Real, { now });
    expose('Date', new Proxy(Real, {
      apply: () => new Real(now()).toString(),
      construct: (target, args, cls) => Reflect.construct(target, args.length === 0 ? [now()] : args, cls),
    }));
    defineProperty(Real.prototype, 'constructor', { value: window.Date });
  };
  followClock();
  let timeOrigin;
  const resetTiming = () => { timeOrigin = Math.round(Date.now() - native.now()); };
  resetTiming();
  // What the host reports and when, until a page asks for it.
  let journal = [];
  // Called for events of the document, and with what the host reports.
  const recorded = (kind, element, ...more) => {
    const now = native.now();
    // Nothing here keeps the element.
    const held = element && new WeakRef(element);
    if (journal === null) internals.record(now, kind, held, ...each(more));
    else if (journal.length < 1000) listPush(journal, [now, kind, held, ...each(more)]);
  };
  section('Performance performance', () => {
    // Times of the document since the origin. What has not happened is 0.
    let navigated = null;
    const timing = create(null);
    for (const name of each(apply(split, timingNames, [' ']))) timing[name] = 0;
    let legacyTiming, navigation;
    const startTiming = () => {
      for (const name in timing) timing[name] = /^(dom[CI]|load|unload|redirect|secure)/.test(name) ? 0 : timeOrigin;
    };
    startTiming();
    internals.record = (now, kind, held, name, initiatorType, nextHopProtocol, ...n) => {
      if (n.length === 0) {
        if (timing[kind]) return;
        timing[kind] = Math.round(timeOrigin + now);
        if (navigated === null) return;
        const data = recordOf(navigated, 'PerformanceNavigationTiming');
        data[kind] = now;
        if (kind === 'loadEventEnd') {
          data.duration = now;
          internals.measured?.(navigated);
        }
        return;
      }
      n = listMap(n, (v) => Math.floor(v * 10) / 10);
      const common = { name, entryType: kind, startTime: Math.max(0, n[0]), duration: 0 };
      let made;
      if (kind === 'paint') made = makeRecord('PerformancePaintTiming', { ...common, paintTime: common.startTime });
      else if (kind === 'largest-contentful-paint') {
        const data = {
          ...common, name: '', url: name, id: held?.deref()?.id ?? '', size: n[1],
          renderTime: common.startTime, loadTime: name === '' ? 0 : common.startTime, paintTime: common.startTime,
        };
        // Do not retain or serialize the element.
        defineProperty(data, 'element', { __proto__: null, get: () => (held?.deref()?.isConnected ? held.deref() : null) });
        made = makeRecord('LargestContentfulPaint', data);
      } else {
        const { 0: start, 1: end, 2: requestStart, 3: responseStart, 4: responseStatus, 5: transferSize, 6: encodedBodySize, 7: decodedBodySize } = n;
        const early = requestStart && start;
        const request = {
          ...common, duration: Math.max(0, end - start), initiatorType, nextHopProtocol, workerStart: 0, redirectStart: 0,
          redirectEnd: 0, fetchStart: start, domainLookupStart: early, domainLookupEnd: early, connectStart: early,
          connectEnd: requestStart, secureConnectionStart: early, requestStart, responseStart, responseEnd: end,
          transferSize, encodedBodySize, decodedBodySize, responseStatus, serverTiming: [],
          renderBlockingStatus: 'non-blocking',
        };
        if (kind === 'navigation') {
          if (navigated !== null) return;
          resetTiming();
          startTiming();
          for (const key in timing) if (request[key] > 0) timing[key] = Math.round(timeOrigin + request[key]);
          timing.domLoading = timing.responseStart;
          navigated = makeRecord('PerformanceNavigationTiming', {
            ...request, initiatorType: 'navigation', duration: 0, unloadEventStart: 0, unloadEventEnd: 0,
            domInteractive: 0, domContentLoadedEventStart: 0, domContentLoadedEventEnd: 0, domComplete: 0,
            loadEventStart: 0, loadEventEnd: 0, type: 'navigate', redirectCount: 0, activationStart: 0,
          });
          addEntry(navigated);
          return;
        }
        made = makeRecord('PerformanceResourceTiming', request);
      }
      addEntry(made);
      internals.measured?.(made);
    };
    const entry = (name, entryType, startTime, duration, detail = null) =>
      makeRecord(entryType === 'mark' ? 'PerformanceMark' : 'PerformanceMeasure', {
        name: `${name}`, entryType, startTime, duration, detail,
      });
    const isTiming = (name) => name !== 'interfaceName' && Object.hasOwn(timing, name);
    const marked = internals.marked = (name, options) => {
      name = `${name}`;
      if (!inWorker && isTiming(name)) throw new DOMException(`'${name}' is a name of the browser`, 'SyntaxError');
      if (options !== undefined && options !== null && typeof options !== 'object' && typeof options !== 'function') throw new TypeError('the options are not an object');
      const start = options?.startTime === undefined ? native.now() : +options.startTime;
      if (!(start >= 0)) throw new TypeError('a time cannot be negative');
      return entry(name, 'mark', start, 0, options?.detail);
    };
    let performance;
    let addEntry;
    class Performance extends EventTarget {
      #marks = new Map(); #measures = [];
      #loading = []; #resources = []; #room = 250;
      constructor(key) { guard(key); super(); }
      #add(e) {
        if (e.entryType !== 'resource') {
          if (this.#loading.length < 200) listPush(this.#loading, e);
        } else if (this.#resources.length < this.#room) {
          listPush(this.#resources, e);
          if (this.#resources.length === this.#room) later(() => dispatch(this, new Event('resourcetimingbufferfull')));
        }
      }
      static { performance = new Performance(only); addEntry = (e) => performance.#add(e); }
      now() { return native.now(); }
      get timeOrigin() { return timeOrigin; }
      get timing() { if (this !== performance) badReceiver(); return legacyTiming ??= makeRecord('PerformanceTiming', timing); }
      get navigation() { if (this !== performance) badReceiver(); return navigation ??= makeRecord('PerformanceNavigation', { type: 0, redirectCount: 0 }); }
      mark(name, options = undefined) {
        need(arguments, 1);
        const e = marked(name, options);
        if (this.#marks.size < 10_000) this.#marks.set(e.name, e);
        internals.measured?.(e);
        return e;
      }
      measure(name, from, to) {
        need(arguments, 1);
        const time = (x) => {
          if (x === undefined) return undefined;
          if (typeof x === 'number') {
            if (x < 0) throw new TypeError('a time cannot be negative');
            return x;
          }
          x = `${x}`;
          const mark = this.#marks.get(x);
          if (mark !== undefined) return mark.startTime;
          if (!isTiming(x)) throw new DOMException(`there is no mark '${x}'`, 'SyntaxError');
          if (inWorker) throw new TypeError(`a worker has no '${x}'`);
          if (x !== 'navigationStart' && timing[x] === 0) throw new DOMException(`'${x}' is still to come`, 'InvalidAccessError');
          return x === 'navigationStart' ? 0 : timing[x] - timeOrigin;
        };
        const options = typeof from === 'object' && from !== null;
        const start = time(options ? from.start : from) ?? 0;
        const end = time(options ? from.end : to) ?? native.now();
        const e = entry(name, 'measure', start, end - start, options ? from.detail : null);
        if (this.#measures.length < 10_000) listPush(this.#measures, e);
        internals.measured?.(e);
        return e;
      }
      clearMarks(name) { if (name === undefined) this.#marks.clear(); else this.#marks.delete(`${name}`); }
      clearMeasures(name) { this.#measures = name === undefined ? [] : listFilter(this.#measures, (e) => e.name !== `${name}`); }
      clearResourceTimings() { this.#resources = []; }
      setResourceTimingBufferSize(size) { this.#room = Math.min(size >>> 0, 10_000); }
      getEntries() { return listSort([...each(this.#loading), ...each(this.#resources), ...each(this.#marks.values()), ...each(this.#measures)], (a, b) => a.startTime - b.startTime); }
      getEntriesByName(name, type) {
        return listFilter(this.getEntries(), (e) => e.name === `${name}` && (type === undefined || e.entryType === type));
      }
      getEntriesByType(type) { return listFilter(this.getEntries(), (e) => e.entryType === type); }
      toJSON() { return { timeOrigin }; }
    }
    defineHandlers([Performance.prototype], ['resourcetimingbufferfull'], (self) => {
      if (self !== performance) badReceiver();
    });
    tag(Performance);
    const known = journal;
    journal = null;
    for (const event of each(known)) internals.record(...each(event));
    return { Performance, performance };
  });

  // ----- storage -----

  // What the areas hold: `local` and `session`, each with its items and their
  // length. Documents of one origin share it, see `prelude_frames.js`.
  let stores = { __proto__: null };
  // Another document of this origin has changed an area.
  internals.stored = (name, key, oldValue, newValue, url) => {
    if (!heard.storage && !(document.body && ownAttr(document.body, 'onstorage') !== null)) return;
    native.task(() => dispatch(window, new (the('StorageEvent'))('storage',
      { key, oldValue, newValue, url, storageArea: the(name) }), true));
  };
  const storageParts = () => {
    const areas = new WeakMap();
    const areaOf = (storage) => areas.get(storage) ?? guard(storage);
    const tellOthers = (name, ...change) => {
      const others = native.kin(true);
      if (others === undefined) return;
      for (let i = 0; i < others.length; i++) others[i].internals.stored(name, change[0], change[1], change[2], href);
    };
    class Storage {
      constructor(key) { guard(key); }
      get length() { return areaOf(this).items.size; }
      key(i) { return [...each(areaOf(this).items.keys())][i] ?? null; }
      getItem(k) { return areaOf(this).items.get(`${k}`) ?? null; }
      setItem(k, v) {
        const area = areaOf(this);
        k = `${k}`;
        v = `${v}`;
        const old = area.items.get(k);
        if (old === v) return;
        const grown = area.length + v.length + (old === undefined ? k.length : -old.length);
        if (grown > 5_000_000) throw new DOMException('the quota has been exceeded', 'QuotaExceededError');
        area.length = grown;
        area.items.set(k, v);
        tellOthers(area.name, k, old ?? null, v);
      }
      removeItem(k) {
        const area = areaOf(this);
        k = `${k}`;
        const old = area.items.get(k);
        if (old === undefined) return;
        area.length -= k.length + old.length;
        area.items.delete(k);
        tellOthers(area.name, k, old, null);
      }
      clear() {
        const area = areaOf(this);
        if (area.items.size === 0) return;
        area.items.clear();
        area.length = 0;
        tellOthers(area.name, null, null, null);
      }
    }
    tag(Storage);
    // Items are properties too, unless a method has the name.
    const isItem = (target, key) => typeof key === 'string' && !(key in target) && areas.get(target).items.has(key);
    const asProperties = {
      get: (target, key, receiver) => (isItem(target, key) ? receiver.getItem(key) : Reflect.get(target, key, receiver)),
      set(target, key, value, receiver) {
        if (typeof key === 'symbol' || key in target) return Reflect.set(target, key, value, receiver);
        receiver.setItem(key, value);
        return true;
      },
      has: (target, key) => key in target || isItem(target, key),
      deleteProperty(target, key) {
        if (isItem(target, key)) areas.get(target).storage.removeItem(key);
        return Reflect.deleteProperty(target, key);
      },
      ownKeys: (target) => [...each(new Set(each([...each(areas.get(target).items.keys()), ...each(ownKeys(target))])))],
      getOwnPropertyDescriptor: (target, key) => (isItem(target, key)
        ? { value: areas.get(target).items.get(key), writable: true, enumerable: true, configurable: true }
        : getOwnPropertyDescriptor(target, key)),
      defineProperty(target, key, d) {
        if (typeof key === 'symbol' || key in target || !('value' in d)) return Reflect.defineProperty(target, key, d);
        areas.get(target).storage.setItem(key, d.value);
        return true;
      },
    };
    const open = (name) => {
      const area = (stores[name] ??= { name, items: new Map(), length: 0 });
      const target = new Storage(only);
      const storage = new Proxy(target, asProperties);
      areas.set(storage, area);
      // The proxy belongs to this document, unlike the area.
      areas.set(target, { items: area.items, storage });
      return storage;
    };
    const localStorage = open('localStorage');
    const sessionStorage = open('sessionStorage');
    class StorageManager {
      constructor(key) { guard(key); }
      async estimate() {
        const usage = listReduce([localStorage, sessionStorage], (n, s) => n + areaOf(s).length * 2, 0);
        const { 0: used, 1: most } = native.part(0).idbUsage(0);
        return { usage: usage + used, quota: 20_000_000 + most };
      }
      // Nothing goes before the user removes it, but for private windows.
      async persist() { return native.part(0).idbUsage(0)[2] === 1; }
      async persisted() { return native.part(0).idbUsage(0)[2] === 1; }
      async getDirectory() {
        the('FileSystemHandle');
        return internals.ownFolder();
      }
    }
    tag(StorageManager);
    return { Storage, StorageManager, localStorage, sessionStorage, storageManager: new StorageManager(only) };
  };
  section('Storage StorageManager', storageParts);
  section('localStorage sessionStorage', storageParts, true);
