
  // ===== prelude_frames.js: windows of other frames =====

  // Script never gets the global object of another frame, but a proxy made in
  // its own context: a view. It asks for the global object on each access, so
  // it follows the frame when that navigates, and learns whether the origins
  // are still the same. `native.peer` answers with the object, with null if
  // the origin is another one, or with undefined if the frame is gone.
  //
  // What this file hands to script of another origin is made here, in the
  // context of the script that reads it: values are numbers, text and views.

  // The number of this frame.
  let ownFrame = 0;
  // Views, and the global objects of this origin -> number of the frame. All
  // documents of an origin share it, as they do `registry` and `handlers`.
  let viewIds = new WeakMap();
  let framesMade;
  const viewOf = (id) => id === ownFrame ? window : (framesMade ??= makeViews())(id);
  const ancestorOrigins = () => {
    const list = [];
    let id = ownFrame;
    for (;;) {
      const parent = native.frameParent(id);
      if (parent === undefined || parent === id) return list;
      listPush(list, native.frameParent(id, true) ?? 'null');
      id = parent;
    }
  };
  const topOf = (id) => {
    for (;;) {
      const above = native.frameParent(id);
      if (above === undefined || above === id) return id;
      id = above;
    }
  };
  // The child frame that a property of a window names: by index or by name.
  const childOf = (id, key) => {
    if (typeof key !== 'string' || key === '') return 0;
    const index = /^(?:0|[1-9]\d{0,8})$/.test(key) ? Number(key) : key;
    return native.frameAt(id, index);
  };
  // Of the arguments of `postMessage`: the origin the receiver must have, `*`
  // for any or `/` for that of the sender, and the list of what is transferred.
  const targetOf = (options, transfer, count) => {
    const dictionary = typeof options === 'object' && options !== null;
    let target = dictionary ? options.targetOrigin : options;
    target = target === undefined ? '/' : `${target}`;
    if (target !== '*' && target !== '/') {
      const url = native.url(target);
      if (url === null) throw new DOMException(`'${target}' is not an origin`, 'SyntaxError');
      // Opaque origins, "null", are equal to none.
      target = url[10] === 'null' ? '' : url[10];
    }
    return [target, work().transferOf(count > 2 ? transfer : dictionary ? options.transfer : undefined)];
  };
  // Navigates a window. References are relative to the document of the script.
  const steer = (id, to, kind) => {
    const url = native.resolveFor(`${to}`);
    if (url === null) throw new DOMException(`'${to}' is not a valid URL`, 'SyntaxError');
    if (begins(url, 'file:') && !begins(href, 'file:')) {
      return native.log(4, `Not allowed to load local resource: ${url}`);
    }
    if (!native.navigate(id, url, kind)) native.log(3, `navigation from script is not supported here: ${url}`);
  };
  const refuse = () => {
    throw new DOMException(`Blocked a frame with origin "${ownOrigin}" from accessing a cross-origin frame.`, 'SecurityError');
  };
  // Asked for by the language itself, and by promises.
  const silent = new Set(each(['then', Symbol.toStringTag, Symbol.hasInstance, Symbol.isConcatSpreadable]));

  const makeViews = () => {
    const views = new Map();
    const crossNames = ['window', 'self', 'location', 'close', 'closed', 'focus', 'blur', 'frames', 'length',
      'top', 'opener', 'parent', 'postMessage'];
    // Functions of the event target of a window look for the window itself.
    const selfish = new Set(each(['addEventListener', 'removeEventListener', 'dispatchEvent']));
    const isObject = (v) => (typeof v === 'object' && v !== null) || typeof v === 'function';
    // Turns the windows of other documents into views of this one.
    const mapped = (v) => {
      if (!isObject(v)) return v;
      const id = viewIds.get(v);
      return id === undefined ? v : viewOf(id);
    };
    const plain = (value) => ({ value, writable: false, enumerable: false, configurable: true });

    const make = (id) => {
      const functions = {
        postMessage(data, options, transfer) {
          if (arguments.length === 0) throw new TypeError('1 argument required, but only 0 present');
          const { 0: target, 1: list } = targetOf(options, transfer, arguments.length);
          work().postTo(id, data, list, target);
        },
        close() {}, blur() {},
        // As the element does it, which is the only one that the document may focus.
        focus() {
          if (native.frameParent(id) !== ownFrame) return;
          for (const e of each(document.querySelectorAll('iframe'))) if (viewIds.get(e.contentWindow) === id) return e.focus();
        },
      };
      const location = new Proxy(create(null), {
        get(_, key) {
          if (key === 'replace') return (functions.replace ??= { replace(to) { steer(id, to, 1); } }.replace);
          return silent.has(key) ? undefined : refuse();
        },
        set(_, key, value) {
          if (key !== 'href') refuse();
          steer(id, value, 0);
          return true;
        },
        has: (_, key) => key === 'href' || key === 'replace' || (silent.has(key) ? false : refuse()),
        ownKeys: () => ['href', 'replace'],
        getOwnPropertyDescriptor(_, key) {
          if (key === 'replace') return plain(this.get(_, key));
          if (key === 'href') return { get: undefined, set(v) { steer(id, v, 0); }, enumerable: false, configurable: true };
          return silent.has(key) ? undefined : refuse();
        },
        defineProperty: refuse,
        deleteProperty: refuse,
        getPrototypeOf: () => null,
        setPrototypeOf: (_, proto) => proto === null,
        preventExtensions: () => false,
      });
      // What script of any origin sees; undefined if it does not see it.
      const cross = (key) => {
        switch (key) {
          case 'window': case 'self': case 'frames': return plain(view);
          case 'location': return plain(location);
          case 'closed': return plain(native.peer(id) === undefined);
          case 'length': return plain(native.frameCount(id));
          case 'top': return plain(viewOf(topOf(id)));
          case 'parent': return plain(viewOf(native.frameParent(id) ?? id));
          case 'opener': return plain(null);
          case 'postMessage': case 'close': case 'focus': case 'blur': return plain(functions[key]);
          default: {
            const child = childOf(id, key);
            return child ? plain(viewOf(child)) : undefined;
          }
        }
      };
      const crossOrRefuse = (key, peer) => {
        const found = cross(key);
        if (found === undefined && peer === null && !silent.has(key)) refuse();
        return found;
      };
      // For the global object of the moment.
      let bound = null;
      let boundTo = null;
      const same = (peer, key) => {
        if (key === 'postMessage') return functions.postMessage;
        const value = Reflect.get(peer, key);
        if (typeof value === 'function' && selfish.has(key)) {
          if (boundTo !== peer) [boundTo, bound] = each([peer, new Map()]);
          let f = bound.get(value);
          if (f === undefined) bound.set(value, (f = { [key](...args) { return apply(value, peer, args); } }[key]));
          return f;
        }
        return mapped(value);
      };
      const view = new Proxy(create(null), {
        get(_, key) {
          const peer = native.peer(id);
          return peer ? same(peer, key) : crossOrRefuse(key, peer)?.value;
        },
        set(_, key, value) {
          if (key === 'location') return steer(id, value, 0), true;
          const peer = native.peer(id);
          if (peer) return Reflect.set(peer, key, value);
          return peer === undefined || refuse();
        },
        has(_, key) {
          const peer = native.peer(id);
          return peer ? Reflect.has(peer, key) : crossOrRefuse(key, peer) !== undefined;
        },
        deleteProperty(_, key) {
          const peer = native.peer(id);
          return peer ? Reflect.deleteProperty(peer, key) : refuse();
        },
        ownKeys() {
          const peer = native.peer(id);
          if (peer) return ownKeys(peer);
          const keys = [...each(crossNames)];
          for (let i = native.frameCount(id) - 1; i >= 0; i--) listUnshift(keys, `${i}`);
          return keys;
        },
        getOwnPropertyDescriptor(_, key) {
          const peer = native.peer(id);
          if (!peer) return crossOrRefuse(key, peer);
          const d = getOwnPropertyDescriptor(peer, key);
          if (d === undefined) return undefined;
          // A proxy may only say so about its target.
          const copy = { ...d, configurable: true };
          if ('value' in copy) copy.value = same(peer, key);
          else if (key === 'window') copy.get = () => view;
          else if ((key === 'self' || key === 'frames') && d.get) {
            copy.get = getOwnPropertyDescriptor({
              get [key]() { return mapped(apply(d.get, this, [])); },
            }, key).get;
          }
          return copy;
        },
        defineProperty(_, key, d) {
          const peer = native.peer(id);
          return peer ? Reflect.defineProperty(peer, key, { ...d, configurable: true }) : refuse();
        },
        getPrototypeOf() {
          const peer = native.peer(id);
          return peer ? getPrototypeOf(peer) : null;
        },
        setPrototypeOf(_, proto) {
          const peer = native.peer(id);
          return proto === (peer ? getPrototypeOf(peer) : null);
        },
        preventExtensions: () => false,
      });
      viewIds.set(view, id);
      return view;
    };
    let prune = 64;
    return (id) => {
      let view = views.get(id);
      if (view === undefined) {
        if (views.size >= prune) {
          // Nobody gets a window that is gone from here any more.
          for (const old of each(views.keys())) if (native.frameParent(old) === undefined) views.delete(old);
          prune = 2 * views.size + 64;
        }
        views.set(id, (view = make(id)));
      }
      return view;
    };
  };

  // Objects of other documents of this origin.
  const isNode = (v) => v instanceof Node || (typeof v === 'object' && native.nodeKind(v) !== 0);
  const isElement = (v) => v instanceof Element || (typeof v === 'object' && native.nodeKind(v) === 1);
  // A document only observes its own nodes. For those of others, an observer
  // has one there: observer -> class -> that one.
  const helpers = new WeakMap();
  const helpersOf = (observer) => [...each(helpers.get(observer)?.values() ?? [])];
  const observeElsewhere = (observer, name, callback, target, options) => {
    const cls = isNode(target) ? native.kinOf(0, target)?.the(name) : undefined;
    if (cls === undefined) return false;
    let all = helpers.get(observer);
    if (all === undefined) helpers.set(observer, (all = new Map()));
    let helper = all.get(cls);
    if (helper === undefined) {
      all.set(cls, (helper = new cls((records) => apply(callback, observer, [records, observer]), options)));
    }
    helper.observe(target, options);
    return true;
  };

  // The hook `kin`: with a number, the view of that window; else what
  // documents of one origin know of each other.
  let own;
  const kin = (id) => id !== undefined ? viewOf(id)
    : own ??= freeze({
      __proto__: null,
      the, internals, registry, handlers, viewIds, stores, originals,
      placeOf: (self) => internals.placeOf?.(self),
    });
  // Called when this document has its place.
  const settle = () => {
    ownFrame = native.frameSelf();
    const other = native.kin();
    if (other !== undefined) ({ registry, handlers, viewIds, stores } = other);
    lends = other !== undefined;
    viewIds.set(window, ownFrame);
  };

  const constant = (name) => (value) => defineProperty(window, name, { value, writable: true, enumerable: true, configurable: true });
  const windowGetters = {
    parent: [() => viewOf(native.frameParent(ownFrame) ?? ownFrame), constant('parent')],
    top: [() => viewOf(topOf(ownFrame))],
    length: [() => native.frameCount(ownFrame), constant('length')],
    closed: [() => native.peer(ownFrame) === undefined],
    frameElement: [() => native.frameElement()],
    name: [() => native.frameName(), (v) => native.frameName(`${v}`)],
  };
  for (const name in windowGetters) {
    const { 0: get, 1: set } = windowGetters[name];
    defineProperty(window, name, { get, set, enumerable: true, configurable: true });
  }
  // The key stays in this realm. Neither endpoint has a reference to the
  // other's global object, even when the two origins happen to match.
  const contacts = new Map();
  const contact = (op, key = '', target = '', data = '') => rare(8).windowContact(op, key, target, data);
  // Any page may lead the window elsewhere that it has opened, and one of the
  // same origin its opener. Only for the same origin is there something to read.
  const contactPlace = (key) => {
    const go = (to, how) => {
      const url = native.resolveFor(`${to}`);
      if (url === null) throw new DOMException(`'${to}' is not a valid URL`, 'SyntaxError');
      contact('go', key, url, how);
    };
    const read = (part) => native.url(contact('href', key) || refuse())[part];
    return freeze({
      __proto__: null,
      get href() { return read(0); },
      set href(to) { go(to, ''); },
      get protocol() { return read(1); },
      get host() { return read(4); },
      get hostname() { return read(5); },
      get port() { return read(6); },
      get pathname() { return read(7); },
      get search() { return read(8); },
      get hash() { return read(9); },
      get origin() { return read(10); },
      assign(to) { go(to, ''); },
      replace(to) { go(to, 'replace'); },
      reload() { contact('reload', key, read(0)); },
      toString() { return read(0); },
    });
  };
  // A window opened empty belongs to whoever has opened it, who sends it to its
  // address later. That and the opener have a `location`.
  const contactView = (key, blank = false) => {
    if (!key) return null;
    if (contacts.has(key)) return contacts.get(key);
    const place = blank || key === 'up' ? contactPlace(key) : undefined;
    const proxy = freeze({
      __proto__: null,
      get location() { return place; },
      set location(to) { if (place) place.href = to; },
      focus() { contact('focus', key); },
      blur() {},
      get closed() { return contact('live', key) !== 'yes'; },
      close() { contact('close', key); },
      postMessage(data, options, transfer) {
        const { 0: wanted, 1: ports } = targetOf(options, transfer, arguments.length);
        const target = wanted === '/' ? ownOrigin : wanted;
        if (!target || target === '*') return;
        if (ports.length) throw new DOMException('Transfers between windows are unavailable', 'DataCloneError');
        const text = JSON.stringify(data);
        if (typeof text !== 'string' || text.length > 16384) throw new DOMException('Unsupported window message', 'DataCloneError');
        contact('post', key, target, text);
      },
    });
    contacts.set(key, proxy);
    return proxy;
  };
  const openWindow = (url = '', target = '_blank', features = '') => {
    const to = `${url}` === '' ? '' : native.resolveFor(`${url}`);
    if (to === null) throw new DOMException(`'${url}' is not a valid URL`, 'SyntaxError');
    target = `${target}`;
    let id = { '': -1, _blank: -1, _self: ownFrame, _parent: native.frameParent(ownFrame) ?? ownFrame, _top: topOf(ownFrame) }[target.toLowerCase()];
    // Of the page's frames, those around this one come first.
    for (let at = ownFrame; id === undefined;) {
      const found = target === native.frameName() ? ownFrame : native.frameAt(at, target);
      if (found || target === native.frameName()) id = found;
      else if (native.frameParent(at) === at) id = -1;
      else at = native.frameParent(at) ?? at;
    }
    if (id >= 0) {
      if (to !== '') if (id === ownFrame) navigate(to); else steer(id, to, 0);
      return viewOf(id);
    }
    const opened = rare(8).openWindow(to, target, `${features}`);
    if (typeof opened === 'string') return contactView(opened, to === '' || to === 'about:blank');
    if (!opened) native.log(3, 'window.open is not supported here');
    return null;
  };
