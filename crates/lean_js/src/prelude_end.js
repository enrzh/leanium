
  // ===== prelude_end.js: console, and installing it all on the window =====

  // ----- console -----

  const show = (v) => {
    if (typeof v === 'string') return v;
    if (typeof v === 'symbol' || typeof v === 'function') return asText(v);
    if (typeof v !== 'object' || v === null) return `${v}`;
    try {
      if (v instanceof Error) return `${v.stack || v}`;
      if (isNode(v)) return isElement(v) ? v.cloneNode(false).outerHTML : v.nodeName;
      return stringify(v) ?? asText(v);
    } catch {
      return Object.prototype.toString.call(v);
    }
  };
  const shown = (args, from) => {
    let text = '';
    for (let i = from; i < args.length; i++) text += (i > from ? ' ' : '') + show(args[i]);
    return text;
  };
  const print = (level) => function () { native.log(level, shown(arguments, 0)); };
  const console = {
    debug: print(0), log: print(1), info: print(2), warn: print(3), error: print(4),
    trace: print(0), dir: print(1), table: print(1), group: print(1), groupCollapsed: print(1),
    groupEnd() {}, time() {}, timeEnd() {}, timeLog() {}, count() {}, countReset() {}, clear() {},
    dirxml: print(1), timeStamp() {}, profile() {}, profileEnd() {},
    assert(ok) { if (!ok) native.log(4, `Assertion failed: ${shown(arguments, 1)}`); },
  };

  section('MediaQueryList', () => {
    class MediaQueryList extends EventTarget {
      #media;
      constructor(key, media) { guard(key); super(); this.#media = media; }
      get media() { return this.#media; }
      get matches() { return rare(8).media(this.#media); }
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
    const time = rare(8).idleTime();
    const end = native.now() + time;
    const step = () => {
      const now = native.now();
      for (const { 0: id, 1: { 0: f, 1: limit } } of each(idle)) {
        if (id > last) break;
        const late = now >= limit;
        if (!late && now >= end) continue;
        idle.delete(id);
        // Each is a task.
        native.task(step);
        f(makeRecord('IdleDeadline', { didTimeout: late, end: late ? now : end }));
        return;
      }
      idling = idle.size > 0;
      if (idling) setTimeout(beIdle, time > 0 ? 1 : 10);
    };
    step();
  };
  // ----- dialogs -----

  // Waits for the answer of the user. Without one to ask, only the log hears.
  const askUser = (kind, name, message, value) => {
    const answer = rare(8).dialog(kind, message, value);
    if (answer === undefined) native.log(2, `${name}: ${message}`);
    return answer;
  };
  define(window, {
    window, fetch,
    getComputedStyle, getSelection, CSS,
    matchMedia: (media) => new (the('MediaQueryList'))(only, `${media}`),
    scrollTo(...args) { scroll(null, false, args); },
    scroll(...args) { scroll(null, false, args); },
    scrollBy(...args) { scroll(null, true, args); },
    focus() {}, blur() {}, print() {}, stop() {}, close() { contact('self'); },
    moveTo() {}, resizeTo() {}, moveBy() {}, resizeBy() {}, captureEvents() {}, releaseEvents() {},
    open: openWindow,
    alert(...m) { askUser(0, 'alert', m.length ? `${m[0]}` : '', ''); },
    confirm(m = '') { return typeof askUser(1, 'confirm', `${m}`, '') === 'string'; },
    prompt(m = '', value = '') { return askUser(2, 'prompt', `${m}`, `${value}`) ?? null; },
    reportError(e) { native.report(e); },
    postMessage(data, options, transfer) {
      if (arguments.length === 0) throw new TypeError('1 argument required, but only 0 present');
      const { 0: target, 1: list } = targetOf(options, transfer, arguments.length);
      // Script of another document has got hold of this function.
      if (native.callsFor() !== ownFrame) return work().postTo(ownFrame, data, list, target);
      const { clone, fireMessage } = work();
      const message = clone(data, list);
      native.task(() => {
        if (target !== '*' && target !== '/' && target !== ownOrigin) return;
        fireMessage(window, message, { origin: ownOrigin, source: window });
      });
    },
    requestIdleCallback(f, options) {
      f = callbackArg(f);
      const timeout = Number(options?.timeout);
      idle.set(++lastIdle, [f, timeout > 0 ? native.now() + timeout : Infinity]);
      if (!idling) setTimeout(beIdle, 1);
      idling = true;
      return lastIdle;
    },
    cancelIdleCallback(id) { idle.delete(Number(id)); },
  });
  for (const { 0: name, 1: axis } of each([['scrollX', 0], ['scrollY', 1], ['pageXOffset', 0], ['pageYOffset', 1]])) {
    defineProperty(window, name, {
      get: () => native.scrollBox(null)?.[axis] ?? 0,
      // Pages may put something else there.
      set(value) { defineProperty(window, name, { value, writable: true }); },
      enumerable: true,
      configurable: true,
    });
  }
  // The screen is what the page can see of it, and follows the window.
  lazy('Screen ScreenOrientation VisualViewport', (name) => {
    const cls = illegal(name, EventTarget, name === 'VisualViewport'
      ? 'width height scale offsetLeft offsetTop pageLeft pageTop'
      : name === 'Screen' ? 'width height availWidth availHeight colorDepth pixelDepth availLeft availTop isExtended orientation'
        : 'angle type');
    const check = (self) => recordOf(self, name);
    defineHandlers([cls.prototype], name === 'VisualViewport' ? ['resize', 'scroll', 'scrollend'] : ['change'], check);
    if (name === 'ScreenOrientation') define(cls.prototype, {
      unlock() { check(this); },
      async lock(orientation) {
        check(this);
        throw new DOMException('the window of a desktop does not turn', 'NotSupportedError');
      },
    });
    return cls;
  });
  let screenOrientation;
  lazy('screen', () => makeRecord('Screen', {
    get width() { return innerWidth; }, get height() { return innerHeight; },
    get availWidth() { return innerWidth; }, get availHeight() { return innerHeight; },
    colorDepth: 24, pixelDepth: 24, availLeft: 0, availTop: 0, isExtended: false,
    get orientation() { return screenOrientation ??= makeRecord('ScreenOrientation', { type: 'landscape-primary', angle: 0 }); },
  }), true);
  lazy('visualViewport', () => makeRecord('VisualViewport', {
    get width() { return innerWidth / this.scale; },
    get height() { return innerHeight / this.scale; },
    get pageLeft() { return (native.scrollBox(null)?.[0] ?? 0) + this.offsetLeft; },
    get pageTop() { return (native.scrollBox(null)?.[1] ?? 0) + this.offsetTop; },
    scale: 1, offsetLeft: 0, offsetTop: 0,
  }), true);
  // Nobody else can answer for these.
  const isLoopback = /^(?:(?:.+\.)?localhost\.?|127(?:\.\d+){3}|\[::1\])$/;
  const regexpExec = RegExp.prototype.exec;
  const localHost = (host) => apply(regexpExec, isLoopback, [host]) !== null;
  const trustedOrigin = (origin) => begins(origin, 'https:') ||
    (begins(origin, 'http:') && localHost(native.url(origin)?.[5] ?? ''));
  let secureContext = false;
  // Read the bindings updated by configure and by the shell on resize.
  const replaceable = {
    get self() { return window; }, get frames() { return window; },
    get opener() { return contactView(contact('opener')); }, get status() { return ''; },
    get screenX() { return 0; }, get screenY() { return 0; },
    get screenLeft() { return 0; }, get screenTop() { return 0; },
    get innerWidth() { return innerWidth; }, get innerHeight() { return innerHeight; },
    get outerWidth() { return innerWidth; }, get outerHeight() { return innerHeight; },
    get devicePixelRatio() { return pixelRatio; },
    get origin() { return ownOrigin; },
  };
  for (const name of each(ownKeys(replaceable))) windowAttribute(name, true, replaceable);
  define(window, {
    get crossOriginIsolated() { return false; },
    get isSecureContext() { return secureContext; },
  });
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
    settle();
    if (workerPort !== undefined) {
      // For shared workers the browser groups owners by security status and
      // supplies their common status here, just as for a single creator.
      secureContext = secureCreator && (parts.protocol !== 'http:' || localHost(parts.hostname));
      return work().enterWorker(workerPort, workerName);
    }
    settleServices();
    // A sandbox hides the origin, not the transport. The embedder also
    // knows about ancestors beyond the local frame tree.
    const safe = ownFrame === 0 ? undefined : native.frameParent(ownFrame, false);
    const trusted = parts.protocol === 'https:' || parts.protocol === 'file:' ||
      (parts.protocol === 'http:' && localHost(parts.hostname)) ||
      (parts.protocol === 'about:' && (safe === true || trustedOrigin(ownOrigin))) ||
      (parts.protocol === 'blob:' && trustedOrigin(parts.origin));
    secureContext = credentialsEnabled = trusted && (safe ?? listEvery(ancestorOrigins(), trustedOrigin));
    if (secureContext) desktopEvents();
    if (native.desktop(0)) {
      if (secureContext) installPads();
      installSpeech();
    }
    if (!credentialsEnabled) {
      delete window.Credential;
      delete window.CredentialsContainer;
      for (const name of each(keyInterfaces.split(' '))) delete window[name];
    } else if (values.Navigator !== undefined) addSecureNavigator(values.Navigator.prototype);
    if (!hasAgentData()) delete window.NavigatorUAData;
    else if (values.Navigator !== undefined) addAgentData(values.Navigator.prototype);
    if (chromeMajor() !== undefined) {
      // No function of it is there, so none is promised. Extensions put their own in its place.
      defineProperty(window, 'chrome', { __proto__: null, value: { app: { isInstalled: false } }, writable: true, enumerable: true, configurable: true });
    }
    // Pages look whether it is there, and then go another way.
    if (!takesSources) for (const name of each(['MediaSource', 'MediaSourceHandle', 'SourceBuffer', 'SourceBufferList'])) delete window[name];
    defineProperty(window, 'window', { get: () => window, enumerable: true, configurable: false });
    defineProperty(window, 'document', { get: () => document, enumerable: true, configurable: false });
    defineProperty(window, 'location', { configurable: false });
    defineProperty(window, 'top', { configurable: false });
  };
  const configure = () => {
    hideSharedMemory();
    heard = create(null);
    languageList = null;
    [userAgent, languages, startUrl, innerWidth, innerHeight, pixelRatio, workerPort, workerName, ownOrigin, takesSources, services, secureCreator, showsPdf] = each(native.environment());
    href = startUrl;
    splitUrl();
    followClock();
    resetTiming();
    forgetSteps();
    exposeCanvas();
    finish();
  };
  expose('console', console);
  defineProperty(window, 'document', { value: document, enumerable: true, writable: false, configurable: true });

  // `scrollend` comes when there was no `scroll` for a while.
  const scrolling = new Map();
  const scrollEnds = (target, bubbles) => {
    clearTimeout(scrolling.get(target));
    scrolling.set(target, setTimeout(() => {
      scrolling.delete(target);
      dispatch(target, new Event('scrollend', { bubbles }), true);
    }, 100));
  };
  // Input of the user, which shadow trees do not keep to themselves.
  const composedTypes = /^(?:(?:dbl|aux)?click|contextmenu|(?:mouse|pointer|touch|key|drag|composition|focus)\w*|(?:before)?input|blur|wheel|drop|copy|cut|paste)$/;
  native.hooks(
    (name, message) => new DOMException(message, name),
    (target, type, bubbles, cancelable) => {
      if (target === window && type === 'pageshow') {
        const event = new (the('PageTransitionEvent'))(type, {
          __proto__: null, bubbles: true, cancelable: true, persisted: false,
        });
        return dispatch(window, event, true, internals, undefined, document);
      }
      if (type === 'scroll' && heard.scrollend) scrollEnds(target, bubbles);
      return dispatch(target, new Event(type, { bubbles, cancelable, composed: composedTypes.test(type) }), true);
    },
    function () { return values.fetchParts && apply(values.fetchParts.fetchDone, undefined, arguments); },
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
    function () { return apply(work().receive, undefined, arguments); },
    (url, worker, type, bytes) => {
      if (worker === undefined) {
        const held = heldBlobs.get(url);
        if (held !== undefined) {
          heldBlobs.delete(url);
          return [held.blob.type, internals.blobBytes(held.blob), held.owner];
        }
        const known = beforeHash(url), blob = objectUrls.get(known);
        // The third is there also if it is `undefined`: native code reads it.
        return internals.isBlob(blob) ? [blob.type, internals.blobBytes(blob), blobOwners.get(known)] : undefined;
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
    (image) => {
      if (image === null) {
        internals.tracks?.sweep();
        return canvasParts?.sweep();
      }
      if (image !== undefined) return canvasParts?.leaves(image);
      canvasParts?.flush();
      webglParts?.flush();
      canvasParts?.sendFrames();
    },
    (kind, ...more) => {
      recorded(kind, ...each(more));
      if (kind === 'loadEventStart') internals.fontsChanged?.();
    },
    the,
    kin,
    // 12 asks for a function of `bootstrap.list`; those from 6 are made when
    // needed.
    function (call, name) {
      if (call === 12) return bootstraps[name];
      if (call === 13) return internals.fontsChanged?.();
      if (call === 14) {
        const element = arguments[3];
        return internals.navigation === undefined
          || internals.navigation.ask(arguments[2] ? 'replace' : 'push', name, { user: true, element, hash: false, same: false });
      }
      if (call === 15) return internals.formControl(name, arguments[2]);
      if (call === 33) return internals.controlAt(name, arguments[2]);
      if (call === 34) return internals.setOptionAt(name, arguments[2], arguments[3]);
      if (call === 16) {
        const name = arguments[2];
        const found = listFilter([...each(document.querySelectorAll('embed[name], form[name], iframe[name], img[name], object'))], (e) => {
          const own = ownAttr(e, 'name');
          return own === name || e.id === name && (e.localName === 'object' || e.localName === 'img' && own !== '');
        });
        if (found.length > 1) return asList('HTMLCollection', found);
        return found[0]?.localName === 'iframe' ? found[0].contentWindow : found[0];
      }
      if (call === 17) return internals.animations?.reported(name);
      if (call === 18) {
        const { 1: target, 2: type, 3: transition, 4: title, 5: elapsedTime, 6: pseudoElement, 7: id } = arguments;
        const init = { bubbles: true, elapsedTime, pseudoElement, animation: internals.animations?.byId(id) ?? null };
        init[transition ? 'propertyName' : 'animationName'] = title;
        return dispatch(target, new (the(transition ? 'TransitionEvent' : 'AnimationEvent'))(type, init), true);
      }
      if (call === 19) {
        fullscreen();
        return internals.fullscreenChanged(name);
      }
      if (call === 28) {
        const CSSStyleSheet = the('CSSStyleSheet');
        return internals.filledSheet(new CSSStyleSheet({ baseURL: arguments[2] }), name);
      }
      if (call === 20) return internals.isValid(name);
      if (call === 29) return apply(services === 3 || begins(name, 'shared-') ? work().sharedNote : service().note, undefined, apply(slice, arguments, [1]));
      if (call === 30) return internals.permissionAnswered?.(name, arguments[2]);
      if (call === 31) return internals.fontAnswered?.(name, arguments[2]);
      if (call === 35) {
        let data;
        try { data = JSON.parse(arguments[3]); } catch { return; }
        return work().fireMessage(window, { data, ports: [] }, { origin: arguments[2], source: contactView(name) });
      }
      if (call === 32) return the('Response'), internals.compileFrom(name, arguments[2]);
      if (call === 24) return goToFragment(name, arguments[2], { user: true, element: arguments[3] });
      if (call === 25) return onName.tell(name, arguments[2]);
      if (call === 21) {
        the('trustedTypes');
        internals.guardFunctions();
        return true;
      }
      if (call === 22) {
        // Source text that is about to be compiled; nothing if it may not.
        the('trustedTypes');
        try {
          return internals.compliant('TrustedScript', name, arguments[2]);
        } catch {
          return undefined;
        }
      }
      if (call === 26 || call === 27) {
        // These may throw.
        the('trustedTypes');
        return call === 26 ? internals.typedSink(name, arguments[2], arguments[3]) : internals.typedAttribute(name, arguments[2], arguments[3], arguments[4]);
      }
      if (call === 23) {
        const { 1: target, 2: disposition, 3: statusCode, 4: lineNumber, 5: columnNumber, 6: documentURI, 7: referrer, 8: blockedURI, 9: effectiveDirective,
          10: originalPolicy, 11: sourceFile, 12: sample } = arguments;
        return dispatch(target ?? (inWorker ? window : document), new (the('SecurityPolicyViolationEvent'))('securitypolicyviolation', {
          bubbles: true, composed: true, disposition, statusCode, lineNumber, columnNumber, documentURI, referrer, blockedURI,
          violatedDirective: effectiveDirective, effectiveDirective, originalPolicy, sourceFile, sample,
        }), true);
      }
      return apply(onHost[call] ?? media().host[call - 6], undefined, apply(slice, arguments, [1]));
    },
  );
  if (startUrl !== 'about:snapshot') finish();
})
