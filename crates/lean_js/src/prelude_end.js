
  // ===== prelude_end.js: console, and installing it all on the window =====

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

  section('MediaQueryList', () => {
    class MediaQueryList extends EventTarget {
      #media;
      constructor(key, media) { guard(key); super(); this.#media = media; }
      get media() { return this.#media; }
      get matches() { return native.media(this.#media); }
      addListener(f) { this.addEventListener('change', f); }
      removeListener(f) { this.removeEventListener('change', f); }
    }
    tag(MediaQueryList);
    defineHandlers([MediaQueryList.prototype], ['change']);
    return { MediaQueryList };
  });

  // Idle callbacks: number -> function and when it can wait no longer.
  const idle = new Map();
  let lastIdle = 0;
  let idling = false; // a period is under way or planned
  // One period: those asked for by now, as long as there is time.
  const beIdle = () => {
    const last = lastIdle;
    const time = native.idleTime();
    const end = native.now() + time;
    const step = () => {
      const now = native.now();
      for (const [id, [f, limit]] of idle) {
        if (id > last) break;
        const late = now >= limit;
        if (!late && now >= end) continue;
        idle.delete(id);
        // Each is a task.
        native.task(step);
        const didTimeout = late && now >= end;
        f(as('IdleDeadline', { didTimeout, timeRemaining: () => Math.max(0, end - native.now()) }));
        return;
      }
      idling = idle.size > 0;
      if (idling) setTimeout(beIdle, time > 0 ? 1 : 10);
    };
    step();
  };
  define(window, {
    window, self: window, frames: window, parent: window, top: window, length: 0,
    fetch,
    screenX: 0, screenY: 0, screenLeft: 0, screenTop: 0,
    crossOriginIsolated: false,
    closed: false, opener: null, frameElement: null, name: '', status: '',
    getComputedStyle, getSelection, CSS,
    matchMedia: (media) => new (the('MediaQueryList'))(only, `${media}`),
    scrollTo(...args) { scroll(null, false, args); },
    scroll(...args) { scroll(null, false, args); },
    scrollBy(...args) { scroll(null, true, args); },
    focus() {}, blur() {}, print() {}, stop() {}, close() {},
    moveTo() {}, resizeTo() {}, moveBy() {}, resizeBy() {}, captureEvents() {}, releaseEvents() {},
    open() { native.log(3, 'window.open is not supported'); return null; },
    alert(m) { native.log(2, `alert: ${m}`); },
    confirm(m) { native.log(2, `confirm: ${m}`); return false; },
    prompt(m) { native.log(2, `prompt: ${m}`); return null; },
    reportError(e) { native.report(e); },
    postMessage(data, options, transfer) {
      if (arguments.length === 0) throw new TypeError('1 argument required, but only 0 present');
      let target = typeof options === 'object' && options !== null ? options.targetOrigin : options;
      target = target === undefined ? '/' : `${target}`;
      if (target !== '*' && target !== '/') {
        const url = native.url(target);
        if (url === null) throw new DOMException(`'${target}' is not an origin`, 'SyntaxError');
        // Opaque origins, "null", are equal to none.
        target = url[10] === 'null' ? '' : url[10];
      }
      const list = arguments.length > 2 ? transfer : typeof options === 'object' ? options?.transfer : undefined;
      const { clone, transferOf, fireMessage } = work();
      const message = clone(data, transferOf(list));
      native.task(() => {
        if (target !== '*' && target !== '/' && target !== parts.origin) return;
        fireMessage(window, message, { origin: parts.origin, source: window });
      });
    },
    requestIdleCallback(f, options) {
      callbackArg(f);
      const timeout = Number(options?.timeout);
      idle.set(++lastIdle, [f, timeout > 0 ? native.now() + timeout : Infinity]);
      if (!idling) setTimeout(beIdle, 1);
      idling = true;
      return lastIdle;
    },
    cancelIdleCallback(id) { idle.delete(Number(id)); },
  });
  for (const [name, axis] of [['scrollX', 0], ['scrollY', 1], ['pageXOffset', 0], ['pageYOffset', 1]]) {
    defineProperty(window, name, {
      get: () => native.scrollBox(null)?.[axis] ?? 0,
      // Pages may put something else there.
      set(value) { defineProperty(window, name, { value, writable: true }); },
      enumerable: true,
      configurable: true,
    });
  }
  lazy('screen', () => as('Screen', {
    width: innerWidth, height: innerHeight, availWidth: innerWidth, availHeight: innerHeight,
    colorDepth: 24, pixelDepth: 24, availLeft: 0, availTop: 0, isExtended: false,
    orientation: as('ScreenOrientation', { type: 'landscape-primary', angle: 0, onchange: null, unlock() {} }),
  }), true);
  lazy('visualViewport', () => as('VisualViewport', {
    width: innerWidth, height: innerHeight, scale: 1, offsetLeft: 0, offsetTop: 0, pageLeft: 0, pageTop: 0,
    onresize: null, onscroll: null, onscrollend: null,
  }), true);
  // What depends on the page's URL and the embedder's settings. A context from
  // a snapshot is made without them and gets them from `configure`.
  const applyEnvironment = () => define(window, {
    innerWidth, innerHeight, outerWidth: innerWidth, outerHeight: innerHeight,
    devicePixelRatio: pixelRatio,
    origin: parts.origin, isSecureContext: parts.protocol !== 'http:',
  });
  applyEnvironment();
  exposeCanvas();
  // Threads that share memory make a clock of any precision. Without
  // cross-origin isolation, which there is not, the constructor is hidden. V8
  // adds it to every new context, also to one from a snapshot.
  const hideSharedMemory = () => {
    if (!window.SharedArrayBuffer) return;
    delete window.SharedArrayBuffer.prototype.constructor;
    delete window.SharedArrayBuffer;
  };
  hideSharedMemory();
  // Makes the global object that of a worker, or fixes the document. A context
  // for a snapshot, which has no URL, stays open for both.
  const finish = () => {
    if (workerPort !== undefined) work().enterWorker(workerPort, workerName);
    else defineProperty(window, 'document', { configurable: false });
  };
  const configure = () => {
    hideSharedMemory();
    [userAgent, language, startUrl, innerWidth, innerHeight, pixelRatio, workerPort, workerName] = native.environment();
    href = startUrl;
    splitUrl();
    followClock();
    resetTiming();
    applyEnvironment();
    exposeCanvas();
    finish();
  };
  expose('console', console);
  defineProperty(window, 'document', { value: document, enumerable: true, writable: false, configurable: true });

  // Input of the user, which shadow trees do not keep to themselves.
  const composedTypes = /^(?:(?:dbl|aux)?click|contextmenu|(?:mouse|pointer|touch|key|drag|composition|focus)\w*|(?:before)?input|blur|wheel|drop|copy|cut|paste)$/;
  native.hooks(
    (name, message) => new DOMException(message, name),
    (target, type, bubbles, cancelable) => dispatch(target,
      new Event(type, { bubbles, cancelable, composed: composedTypes.test(type) }), true),
    (...args) => values.fetchParts?.fetchDone(...args),
    () => internals.deliver?.(),
    reactions,
    decorate,
    construct,
    hideUnslotted,
    configure,
    (message, filename, lineno, colno, error) => !dispatch(window,
      new (the('ErrorEvent'))('error', { cancelable: true, message, filename, lineno, colno, error }), true),
    (promise, reason) => !dispatch(window,
      new (the('PromiseRejectionEvent'))('unhandledrejection', { cancelable: true, promise, reason }), true),
    (...args) => work().receive(...args),
    (url, worker, type, bytes) => {
      if (worker === undefined) {
        const blob = objectUrls.get(withoutFragment(url));
        return isA('Blob', blob) ? [blob.type, internals.blobBytes(blob)] : undefined;
      }
      if (bytes !== undefined) {
        const blob = new (the('Blob'))(only, { bytes, type });
        blobOwners.set(url, worker);
        objectUrls.set(url, blob);
        return;
      }
      if (blobOwners.get(url) === worker) forgetBlob(url);
    },
    onSocket,
    () => values.fetchParts?.onArrived(),
    (id, list) => internals.onLayout?.(id, list),
    () => canvasParts?.flush(),
    recorded,
    the,
  );
  if (startUrl !== 'about:blank') finish();
})
