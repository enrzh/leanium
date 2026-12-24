
  // ===== prelude_apis.js: tasks with priorities, navigation, trusted types, caches =====

  // Nothing of this exists before a page asks for it.

  // ----- scheduler -----

  section('Scheduler TaskController TaskSignal TaskPriorityChangeEvent scheduler', () => {
    const AbortSignal = the('AbortSignal');
    const AbortController = the('AbortController');
    const TaskPriorityChangeEvent = eventClass('TaskPriorityChangeEvent', Event, { previousPriority: 'user-visible' });
    const levels = ['user-blocking', 'user-visible', 'background'];
    const levelOf = (name) => {
      const level = levels.indexOf(`${name}`);
      if (level < 0) throw new TypeError(`'${name}' is not a priority`);
      return level;
    };
    // Two for each level: what goes on after `yield`, then what is new.
    const queues = levels.flatMap(() => [new Set(), new Set()]);
    const queueOf = (task) => queues[(task.level ?? priorities.get(task.signal) ?? 1) * 2 + (task.isNew ? 1 : 0)];
    let current = null;
    const next = () => {
      for (const queue of queues) {
        for (const task of queue) {
          queue.delete(task);
          task.leave?.();
          const before = current;
          current = task;
          try {
            task.resolve(task.f?.());
          } catch (e) {
            task.reject(e);
          } finally {
            current = before;
          }
          return;
        }
      }
    };
    const put = (task) => {
      if (task.gone) return;
      queueOf(task).add(task);
      native.task(next);
    };
    const add = (task, delay) => {
      const { signal } = task;
      if (signal) {
        if (signal.aborted) return task.reject(signal.reason);
        const stop = () => {
          task.gone = true;
          queueOf(task).delete(task);
          task.reject(signal.reason);
        };
        signal.addEventListener('abort', stop, { once: true });
        task.leave = () => signal.removeEventListener('abort', stop);
      }
      if (delay > 0) setTimeout(put, delay, task);
      else put(task);
    };
    const priorities = new WeakMap();
    class TaskSignal extends AbortSignal {
      constructor() { throw new TypeError('Illegal constructor'); }
      get priority() { return levels[priorities.get(this) ?? guard(this)]; }
      static any(signals, options) {
        const all = [...signals];
        const { priority = 'user-visible' } = options ?? {};
        const signal = setPrototypeOf(AbortSignal.any(all), TaskSignal.prototype);
        const from = priorities.has(priority) ? priority : undefined;
        priorities.set(signal, from ? priorities.get(from) : levelOf(priority));
        from?.addEventListener('prioritychange', () => change(signal, priorities.get(from)));
        return signal;
      }
    }
    const change = (signal, level) => {
      const old = priorities.get(signal);
      if (level === old) return;
      const moved = [];
      for (const queue of queues) {
        for (const task of queue) {
          if (task.signal !== signal || task.level !== undefined) continue;
          queue.delete(task);
          moved.push(task);
        }
      }
      priorities.set(signal, level);
      for (const task of moved) queueOf(task).add(task);
      dispatch(signal, new TaskPriorityChangeEvent('prioritychange', { previousPriority: levels[old] }), true);
    };
    class TaskController extends AbortController {
      #changing = false;
      constructor(init) {
        super();
        const level = levelOf(init?.priority ?? 'user-visible');
        priorities.set(setPrototypeOf(this.signal, TaskSignal.prototype), level);
      }
      setPriority(priority) {
        const level = levelOf(priority);
        if (this.#changing) throw new DOMException('the priority is being changed', 'NotAllowedError');
        this.#changing = true;
        try {
          change(this.signal, level);
        } finally {
          this.#changing = false;
        }
      }
    }
    class Scheduler {
      constructor(key) { guard(key); }
      postTask(callback, options) {
        return new Promise((resolve, reject) => {
          const f = callbackArg(callback);
          const { signal, priority, delay = 0 } = options ?? {};
          if (signal !== undefined && !(signal instanceof AbortSignal)) throw new TypeError('the signal is not an AbortSignal');
          const level = priority === undefined ? undefined : levelOf(priority);
          const wait = Number(delay);
          if (!(wait >= 0)) throw new TypeError('the delay is not valid');
          add({ f, resolve, reject, signal, level, isNew: true }, wait);
        });
      }
      yield() {
        return new Promise((resolve, reject) => {
          add({ resolve, reject, signal: current?.signal, level: current?.level, isNew: false }, 0);
        });
      }
    }
    tag(Scheduler);
    tag(TaskSignal);
    tag(TaskController);
    defineHandlers([TaskSignal.prototype], ['prioritychange']);
    return { Scheduler, TaskController, TaskSignal, TaskPriorityChangeEvent, scheduler: new Scheduler(only) };
  });

  // ----- navigation -----

  const navigationParts = () => {
    const NavigationCurrentEntryChangeEvent = eventClass('NavigationCurrentEntryChangeEvent', Event, { navigationType: null, from: null });
    // Entries as script sees them.
    const seen = new WeakMap();
    let raw;
    class NavigationHistoryEntry extends EventTarget {
      #entry;
      constructor(key, entry) { guard(key); super(); this.#entry = entry; }
      static { raw = (e) => (#entry in e ? e.#entry : guard()); }
      get url() { return this.#entry.url ?? firstUrl; }
      get key() { return this.#entry.key ??= the('crypto').randomUUID(); }
      get id() { return this.#entry.id ??= the('crypto').randomUUID(); }
      get index() { return steps.list.indexOf(this.#entry); }
      get sameDocument() { return this.index >= 0; }
      getState() { return copyOf(this.#entry.state); }
    }
    // The URL of the entry that the document was loaded with.
    const firstUrl = steps.first;
    const copyOf = (state) => (state === undefined ? undefined : work().clone(state, []).data);
    const shown = (entry) => {
      let e = seen.get(entry);
      if (e === undefined) seen.set(entry, e = new NavigationHistoryEntry(only, entry));
      return e;
    };
    class NavigationDestination {
      #to;
      constructor(key, to) { guard(key); this.#to = to; }
      get url() { return this.#to.url; }
      get key() { return this.#to.entry ? shown(this.#to.entry).key : ''; }
      get id() { return this.#to.entry ? shown(this.#to.entry).id : ''; }
      get index() { return this.#to.entry ? shown(this.#to.entry).index : -1; }
      get sameDocument() { return this.#to.same; }
      getState() { return copyOf(this.#to.state); }
    }
    let handlersOf;
    class NavigateEvent extends Event {
      #handlers = null; #init;
      constructor(type, init) {
        super(type, init);
        if (init?.destination === undefined || init.signal === undefined) throw new TypeError('a destination and a signal are required');
        this.#init = init;
      }
      static { handlersOf = (e) => e.#handlers; }
      get navigationType() { return this.#init.navigationType ?? 'push'; }
      get destination() { return this.#init.destination; }
      get canIntercept() { return !!this.#init.canIntercept; }
      get userInitiated() { return !!this.#init.userInitiated; }
      get hashChange() { return !!this.#init.hashChange; }
      get signal() { return this.#init.signal; }
      get formData() { return this.#init.formData ?? null; }
      get downloadRequest() { return this.#init.downloadRequest ?? null; }
      get info() { return this.#init.info; }
      get hasUAVisualTransition() { return false; }
      get sourceElement() { return this.#init.sourceElement ?? null; }
      intercept(options) {
        if (!this.isTrusted) throw new DOMException('the event is not of the browser', 'SecurityError');
        if (!this.canIntercept) throw new DOMException('this navigation cannot be intercepted', 'SecurityError');
        if (!internals.busy(this) || this.defaultPrevented) throw new DOMException('it is too late to intercept', 'InvalidStateError');
        const handler = options?.handler;
        (this.#handlers ??= []).push(handler === undefined ? () => {} : callbackArg(handler));
      }
      scroll() {}
    }
    class NavigationTransition {
      #init;
      constructor(key, init) { guard(key); this.#init = init; }
      get navigationType() { return this.#init.type; }
      get from() { return this.#init.from; }
      get finished() { return this.#init.finished; }
    }
    const quiet = (promise) => { promise.catch(() => {}); return promise; };
    const later2 = () => {
      const d = {};
      d.promise = quiet(new Promise((resolve, reject) => { d.resolve = resolve; d.reject = reject; }));
      return d;
    };
    const aborted = () => new DOMException('the navigation was stopped', 'AbortError');
    const failure = (error) => dispatch(navigation, new (the('ErrorEvent'))('navigateerror', { error, message: `${error?.message ?? error}` }), true);
    // The navigation that is under way: what stops it and what waits for it.
    let ongoing = null;
    let transition = null;
    const stop = () => {
      const old = ongoing;
      if (old === null) return;
      ongoing = transition = null;
      const reason = aborted();
      old.controller.abort(reason);
      failure(reason);
      old.committed.reject(reason);
      old.finished.reject(reason);
    };
    const settle = (mine, error, failed) => {
      if (ongoing !== mine) return;
      ongoing = transition = null;
      if (failed) {
        mine.controller.abort(error);
        failure(error);
        mine.finished.reject(error);
      } else {
        dispatch(navigation, new Event('navigatesuccess'), true);
        mine.finished.resolve(navigation.currentEntry);
      }
    };
    // What `navigation.navigate` and the like want of the next one.
    let wanted = null;
    // Asks the page. `false` if it does not want the navigation.
    const ask = (type, url, options) => {
      stop();
      const own = wanted;
      wanted = null;
      const controller = new (the('AbortController'))();
      const mine = { controller, committed: own?.committed ?? later2(), finished: own?.finished ?? later2(), type, handlers: null, state: own?.state };
      const destination = new NavigationDestination(only, {
        url, same: !!options.same, entry: options.entry, state: options.entry ? options.entry.state : own?.state,
      });
      const event = new NavigateEvent('navigate', {
        cancelable: type !== 'traverse', navigationType: type, destination, signal: controller.signal, info: own?.info,
        canIntercept: begins(url, `${ownOrigin}/`) || beforeHash(url) === beforeHash(href),
        hashChange: !!options.hash, userInitiated: !!options.user, sourceElement: options.element,
      });
      ongoing = mine;
      const go = dispatch(navigation, event, true);
      if (ongoing !== mine) return false;
      if (!go) {
        stop();
        return false;
      }
      mine.handlers = handlersOf(event);
      return true;
    };
    const run = (from) => {
      const mine = ongoing;
      if (mine === null) return;
      const entry = navigation.currentEntry;
      mine.committed.resolve(entry);
      const { handlers } = mine;
      if (handlers === null) return settle(mine);
      transition = new NavigationTransition(only, { type: mine.type, from, finished: mine.finished.promise });
      const all = handlers.map((f) => {
        try {
          return f();
        } catch (e) {
          return Promise.reject(e);
        }
      });
      Promise.all(all).then(() => settle(mine), (e) => settle(mine, e, true));
    };
    // The document has another current entry.
    const entered = (type, old) => {
      const from = shown(old);
      dispatch(navigation, new NavigationCurrentEntryChangeEvent('currententrychange', { navigationType: type, from }), true);
      if (type !== null) run(from);
    };
    internals.navigation = {
      // True if the navigation goes on: to another document, or within this one
      // once its caller has changed the URL and calls `entered`.
      ask(type, url, options = {}) {
        if (!ask(type, url, options)) return false;
        if (ongoing.handlers === null) {
          if (options.same) return true;
          // The document will go, so nobody hears more of it.
          ongoing = null;
          return true;
        }
        // The page shows the other URL by itself.
        const old = steps.list[steps.at];
        if (moveTo(url)) enter(url, type !== 'push', null, ongoing.state);
        entered(type, old);
        return false;
      },
      state: () => ongoing?.state,
      entered,
    };
    const start = (options, f) => {
      const mine = { committed: later2(), finished: later2(), info: options?.info, state: undefined };
      try {
        if (options?.state !== undefined) mine.state = copyOf(options.state);
        wanted = mine;
        f(mine);
      } catch (e) {
        mine.committed.reject(e);
        mine.finished.reject(e);
      }
      if (wanted === mine) wanted = null;
      return { committed: mine.committed.promise, finished: mine.finished.promise };
    };
    const refuse = (name, why) => { throw new DOMException(why, name); };
    class Navigation extends EventTarget {
      constructor(key) { guard(key); super(); }
      entries() { return steps.list.map(shown); }
      get currentEntry() { return shown(steps.list[steps.at]); }
      get transition() { return transition; }
      get activation() { return null; }
      get canGoBack() { return steps.at > 0; }
      get canGoForward() { return steps.at < steps.list.length - 1; }
      updateCurrentEntry(options) {
        if (options?.state === undefined) throw new TypeError('a state is required');
        const entry = steps.list[steps.at];
        entry.state = copyOf(options.state);
        entered(null, entry);
      }
      navigate(url, options) {
        const to = native.resolve(`${url}`);
        return start(options, () => {
          if (to === null) refuse('SyntaxError', `'${url}' is not a valid URL`);
          const how = options?.history ?? 'auto';
          if (begins(to, 'javascript:')) refuse('NotSupportedError', 'the URL is a script');
          navigate(to, how === 'replace' || (how === 'auto' && to === href) ? 1 : 0);
        });
      }
      reload(options) {
        return start(options, (mine) => {
          mine.state ??= steps.list[steps.at].state;
          reload();
        });
      }
      traverseTo(key, options) {
        return start(options, (mine) => {
          const { list, at } = steps;
          const i = list.findIndex((e) => shown(e).key === `${key}`);
          if (i < 0) refuse('InvalidStateError', 'there is no entry with this key');
          if (i === at) {
            mine.committed.resolve(shown(list[at]));
            return mine.finished.resolve(shown(list[at]));
          }
          // The host answers with `restored`.
          travelling = mine;
          if (!rare(8).historyGo(i - at)) refuse('InvalidStateError', 'there is no history');
        });
      }
      back(options) {
        if (!this.canGoBack) return start(options, () => refuse('InvalidStateError', 'there is no entry before this one'));
        return this.traverseTo(shown(steps.list[steps.at - 1]).key, options);
      }
      forward(options) {
        if (!this.canGoForward) return start(options, () => refuse('InvalidStateError', 'there is no entry after this one'));
        return this.traverseTo(shown(steps.list[steps.at + 1]).key, options);
      }
    }
    let travelling = null;
    internals.navigation.travel = (entry) => {
      wanted = travelling;
      travelling = null;
      ask('traverse', entry.url ?? firstUrl, { same: true, entry });
    };
    for (const cls of [Navigation, NavigationHistoryEntry, NavigationDestination, NavigateEvent, NavigationTransition]) tag(cls);
    defineHandlers([Navigation.prototype], ['navigate', 'navigatesuccess', 'navigateerror', 'currententrychange']);
    defineHandlers([NavigationHistoryEntry.prototype], ['dispose']);
    const navigation = new Navigation(only);
    return {
      Navigation, NavigationHistoryEntry, NavigationDestination, NavigateEvent, NavigationTransition,
      NavigationCurrentEntryChangeEvent, navigation,
    };
  };
  section('Navigation NavigationHistoryEntry NavigationDestination NavigateEvent NavigationTransition '
    + 'NavigationCurrentEntryChangeEvent', navigationParts);
  section('navigation', navigationParts, true);

  // ----- trusted types -----

  section('TrustedHTML TrustedScript TrustedScriptURL TrustedTypePolicy TrustedTypePolicyFactory trustedTypes', () => {
    let make;
    const kinds = {};
    const isOf = {};
    const textOf = {};
    let ruleOf;
    for (const name of ['TrustedHTML', 'TrustedScript', 'TrustedScriptURL']) {
      const cls = { [name]: class {
        #text;
        constructor(key, text) {
          guard(key);
          this.#text = text;
          // `eval` compiles what is in it.
          if (name === 'TrustedScript') rare(5).codeLike(this, text);
        }
        static {
          isOf[name] = (v) => typeof v === 'object' && v !== null && #text in v;
          textOf[name] = (v) => v.#text;
        }
        toString() { return this.#text; }
        toJSON() { return this.#text; }
      } }[name];
      tag(cls, name);
      kinds[name] = cls;
    }
    class TrustedTypePolicy {
      #name; #rules;
      constructor(key, name, rules) { guard(key); this.#name = name; this.#rules = rules; }
      get name() { return this.#name; }
      static {
        ruleOf = (policy, rule) => policy.#rules[rule];
        make = (policy, rule, kind, args) => {
          const f = policy.#rules[rule];
          if (typeof f !== 'function') throw new TypeError(`the policy '${policy.#name}' has no ${rule}`);
          const [input, ...more] = args;
          const out = apply(f, undefined, [`${input}`, ...more]);
          return new kinds[kind](only, out === null || out === undefined ? '' : `${out}`);
        };
      }
      createHTML(input, ...more) { return make(this, 'createHTML', 'TrustedHTML', [input, ...more]); }
      createScript(input, ...more) { return make(this, 'createScript', 'TrustedScript', [input, ...more]); }
      createScriptURL(input, ...more) { return make(this, 'createScriptURL', 'TrustedScriptURL', [input, ...more]); }
    }
    let defaultPolicy = null;
    const names = new Set();
    const emptyHTML = new kinds.TrustedHTML(only, '');
    const emptyScript = new kinds.TrustedScript(only, '');
    // Element, attribute and what it takes.
    const attributes = {
      __proto__: null,
      'iframe srcdoc': 'TrustedHTML', 'script src': 'TrustedScriptURL', 'embed src': 'TrustedScriptURL',
      'object data': 'TrustedScriptURL', 'object codebase': 'TrustedScriptURL',
    };
    const properties = {
      __proto__: null,
      'iframe srcdoc': 'TrustedHTML', 'script src': 'TrustedScriptURL', 'script text': 'TrustedScript',
      'script innerText': 'TrustedScript', 'script textContent': 'TrustedScript', 'embed src': 'TrustedScriptURL',
      'object data': 'TrustedScriptURL', 'object codeBase': 'TrustedScriptURL',
    };
    const htmlNamespace = 'http://www.w3.org/1999/xhtml';
    class TrustedTypePolicyFactory {
      constructor(key) { guard(key); }
      createPolicy(name, rules = undefined) {
        need(arguments, 1);
        name = `${name}`;
        const again = names.has(name);
        if (!rare(8).allowsTypes(name, again)) throw new TypeError(`the content security policy forbids a policy '${name}'`);
        if (name === 'default' && defaultPolicy !== null) throw new TypeError("there is a policy 'default' already");
        const own = { __proto__: null };
        for (const rule of ['createHTML', 'createScript', 'createScriptURL']) {
          const f = rules?.[rule];
          if (f !== undefined && f !== null) own[rule] = callbackArg(f);
        }
        const policy = new TrustedTypePolicy(only, name, own);
        if (name === 'default') defaultPolicy = policy;
        names.add(name);
        return policy;
      }
      isHTML(v) { return isOf.TrustedHTML(v); }
      isScript(v) { return isOf.TrustedScript(v); }
      isScriptURL(v) { return isOf.TrustedScriptURL(v); }
      get emptyHTML() { return emptyHTML; }
      get emptyScript() { return emptyScript; }
      get defaultPolicy() { return defaultPolicy; }
      getAttributeType(tagName, attribute, elementNs, attrNs) {
        attribute = `${attribute}`.toLowerCase();
        if (attrNs) return null;
        if ((elementNs || htmlNamespace) === htmlNamespace) {
          const known = attributes[`${`${tagName}`.toLowerCase()} ${attribute}`];
          if (known) return known;
        }
        return attribute.startsWith('on') && attribute in document.documentElement ? 'TrustedScript' : null;
      }
      getPropertyType(tagName, property, elementNs) {
        if ((elementNs || htmlNamespace) !== htmlNamespace) return null;
        return properties[`${`${tagName}`.toLowerCase()} ${property}`]
          ?? (`${property}` === 'innerHTML' || `${property}` === 'outerHTML' ? 'TrustedHTML' : null);
      }
    }
    tag(TrustedTypePolicy);
    tag(TrustedTypePolicyFactory);

    // ----- `require-trusted-types-for 'script'` -----

    // 0 if the document does not have it, 1 if it is only reported, 2 if it is
    // enforced.
    let level = 0;
    const rules = { TrustedHTML: 'createHTML', TrustedScript: 'createScript', TrustedScriptURL: 'createScriptURL' };
    // The text of a value of this kind; of others, what the default policy
    // makes of it.
    internals.trustedText = (kind, v) => (isOf[kind](v) ? textOf[kind](v) : undefined);
    const kinOf = (v) => (typeof v === 'object' && v !== null || typeof v === 'function' ? native.kinOf?.(0, v)?.internals : undefined);
    const textIn = (kind, v) => internals.trustedText(kind, v) ?? kinOf(v)?.trustedText?.(kind, v);
    // `it` is what the text is for. If it belongs to another document, what
    // that one requires counts, whose function ever was called.
    const compliant = internals.compliant = (kind, value, sink, it = undefined) => {
      const known = textIn(kind, value);
      if (known !== undefined) return known;
      value = `${value}`;
      const other = kinOf(it);
      return other === undefined ? admitted(kind, value, sink) : other.admitted === undefined ? value : other.admitted(kind, value, sink);
    };
    const admitted = internals.admitted = (kind, value, sink) => {
      if (level === 0) return value;
      const rule = defaultPolicy === null ? undefined : ruleOf(defaultPolicy, rules[kind]);
      const text = rule === undefined ? null : apply(rule, undefined, [value, kind, sink]) ?? null;
      if (text !== null) return `${text}`;
      rare(8).typesViolated(sink, value);
      if (level === 2) throw new TypeError(`this document requires ${kind} for '${sink}'`);
      return value;
    };
    const { construct } = Reflect;
    const SVG = 'http://www.w3.org/2000/svg';
    const MATHML = 'http://www.w3.org/1998/Math/MathML';
    const XLINK = 'http://www.w3.org/1999/xlink';
    // What an attribute takes and what it is called in reports, or undefined.
    // Not by a property, which the element may have for a control in it.
    const said = (name) => getOwnPropertyDescriptor(Element.prototype, name).get;
    const localOf = said('localName');
    const spaceOf = said('namespaceURI');
    const kindOf = (element, ns, name) => {
      const localName = apply(localOf, element, []);
      const namespaceURI = apply(spaceOf, element, []);
      if (ns === null && begins(name, 'on')) {
        const known = namespaceURI === XHTML || namespaceURI === SVG || namespaceURI === MATHML;
        return known && (name in window || name in HTMLElement.prototype || name in SVGElement.prototype) ? ['TrustedScript', `Element ${name}`] : undefined;
      }
      if (localName === 'script') {
        if (namespaceURI === XHTML && ns === null && name === 'src') return ['TrustedScriptURL', 'HTMLScriptElement src'];
        if (namespaceURI === SVG && (ns === null || ns === XLINK) && name === 'href') return ['TrustedScriptURL', 'SVGScriptElement href'];
      }
      if (localName === 'iframe' && namespaceURI === XHTML && ns === null && name === 'srcdoc') return ['TrustedHTML', 'HTMLIFrameElement srcdoc'];
      return undefined;
    };
    // Puts the check before everything that makes script of text. Until a
    // document asks for it, all of that is as if there were none.
    const guardSinks = () => {
      const method = (target, name, check) => {
        const old = target?.[name];
        if (typeof old !== 'function') return;
        const made = { [name](...args) {
          check(args, this);
          return apply(old, this, args);
        } }[name];
        defineProperty(made, 'length', { value: old.length, configurable: true });
        const now = getOwnPropertyDescriptor(target, name);
        if (now === undefined || now.configurable) defineProperty(target, name, { value: made, writable: true, enumerable: true, configurable: true });
      };
      const setter = (proto, name, set, from = proto) => {
        const old = getOwnPropertyDescriptor(from, name);
        if (old?.set === undefined) return;
        const it = { set [name](v) { set(this, v, old.set); } };
        defineProperty(proto, name, { get: old.get, set: getOwnPropertyDescriptor(it, name).set, enumerable: true, configurable: true });
      };
      const orEmpty = (v) => (v === null ? '' : v);
      const plain = (proto, name, kind, sink, empty = false) => setter(proto, name,
        (it, v, set) => apply(set, it, [compliant(kind, empty ? orEmpty(v) : v, sink, it)]));
      const first = (at, kind, sink) => (args, it) => { if (args.length > at) args[at] = compliant(kind, args[at], sink, it); };
      const scope = inWorker ? 'WorkerGlobalScope' : 'Window';
      for (const name of ['setTimeout', 'setInterval']) {
        method(window, name, (args) => { if (args.length > 0 && typeof args[0] !== 'function') args[0] = compliant('TrustedScript', args[0], `${scope} ${name}`); });
      }
      if (inWorker) return;
      const E = Element.prototype;
      plain(E, 'innerHTML', 'TrustedHTML', 'Element innerHTML', true);
      plain(E, 'outerHTML', 'TrustedHTML', 'Element outerHTML', true);
      plain(ShadowRoot.prototype, 'innerHTML', 'TrustedHTML', 'ShadowRoot innerHTML', true);
      method(E, 'insertAdjacentHTML', first(1, 'TrustedHTML', 'Element insertAdjacentHTML'));
      method(E, 'setHTMLUnsafe', first(0, 'TrustedHTML', 'Element setHTMLUnsafe'));
      method(ShadowRoot.prototype, 'setHTMLUnsafe', first(0, 'TrustedHTML', 'ShadowRoot setHTMLUnsafe'));
      method(the('Range').prototype, 'createContextualFragment', first(0, 'TrustedHTML', 'Range createContextualFragment'));
      method(the('DOMParser').prototype, 'parseFromString', first(0, 'TrustedHTML', 'DOMParser parseFromString'));
      method(Document, 'parseHTMLUnsafe', first(0, 'TrustedHTML', 'Document parseHTMLUnsafe'));
      const { write } = Document.prototype;
      for (const name of ['write', 'writeln']) {
        method(Document.prototype, name, () => {});
        defineProperty(Document.prototype, name, { value: { [name](...parts) {
          let trusted = true;
          let text = '';
          for (let i = 0; i < parts.length; i++) {
            const known = textIn('TrustedHTML', parts[i]);
            if (known === undefined) trusted = false;
            text += known ?? `${parts[i]}`;
          }
          apply(write, this, [(trusted ? text : compliant('TrustedHTML', text, `Document ${name}`, this)) + (name === 'write' ? '' : '\n')]);
        } }[name], writable: true, enumerable: true, configurable: true });
      }
      const attribute = (element, ns, name, value) => {
        const found = kindOf(element, ns, name);
        return found === undefined ? value : compliant(found[0], value, found[1], element);
      };
      method(E, 'setAttribute', (args, it) => {
        if (args.length < 2) return;
        args[0] = `${args[0]}`;
        args[1] = attribute(it, null, apply(spaceOf, it, []) === XHTML ? apply(toLowerCase, args[0], []) : args[0], args[1]);
      });
      method(E, 'setAttributeNS', (args, it) => {
        if (args.length < 3) return;
        // Made text once, as it could be another the next time.
        const ns = args[0] = args[0] === null || args[0] === undefined ? null : `${args[0]}`;
        const name = args[1] = `${args[1]}`;
        args[2] = attribute(it, ns === '' ? null : ns, apply(cut, name, [apply(indexOf, name, [':']) + 1]), args[2]);
      });
      const protoOf = (tag) => getPrototypeOf(apply(nativeCreate, document, [tag]));
      plain(protoOf('iframe'), 'srcdoc', 'TrustedHTML', 'HTMLIFrameElement srcdoc');
      const script = protoOf('script');
      plain(script, 'src', 'TrustedScriptURL', 'HTMLScriptElement src');
      const content = getOwnPropertyDescriptor(Node.prototype, 'textContent').set;
      const text = (name, from) => setter(script, name, (it, v) => {
        v = compliant('TrustedScript', orEmpty(v), `HTMLScriptElement ${name}`, it);
        apply(content, it, [v]);
        rare(8).trustScript(it, v);
      }, from);
      text('text', script);
      text('textContent', Node.prototype);
      text('innerText', HTMLElement.prototype);
    };
    internals.requireTypes = (now) => {
      const before = level;
      level = now;
      if (!internals.typed) {
        internals.typed = compliant;
        guardSinks();
      }
      if (before === 0 && now > 0) guardFunctions();
    };
    // `Function` of nothing but trusted types makes trusted code, which V8 does
    // not tell: it only shows the whole text.
    const makers = [];
    const guardFunctions = () => {
      if (makers.length > 0) return;
      const kinds = [[Function, 'function'], [async function () {}, 'async function'], [function* () {}, 'function*'], [async function* () {}, 'async function*']];
      for (let k = 0; k < 4; k++) {
        const real = k === 0 ? Function : getPrototypeOf(kinds[k][0]).constructor;
        const word = kinds[k][1];
        const { name, prototype } = real;
        const made = { [name]: function () {
          const texts = [];
          let last = '';
          let params = '';
          let trusted = arguments.length > 0;
          for (let i = 0; i < arguments.length; i++) {
            const text = textIn('TrustedScript', arguments[i]);
            if (text === undefined) trusted = false;
            defineProperty(texts, i, { __proto__: null, value: last = text ?? arguments[i], writable: true, enumerable: true, configurable: true });
            if (trusted && i < arguments.length - 1) params += (i > 0 ? ',' : '') + text;
          }
          if (trusted) rare(8).trustSource(`(${word} anonymous(${params}\n) {\n${last}\n})`);
          return construct(real, texts, new.target === undefined || new.target === made ? real : new.target);
        } }[name];
        defineProperty(made, 'prototype', { value: prototype, writable: false });
        defineProperty(made, 'length', { value: 1, configurable: true });
        if (k > 0) setPrototypeOf(made, makers[0]);
        defineProperty(prototype, 'constructor', { value: made });
        makers[k] = made;
      }
      expose('Function', makers[0]);
    };
    return { ...kinds, TrustedTypePolicy, TrustedTypePolicyFactory, trustedTypes: new TrustedTypePolicyFactory(only) };
  });

  // ----- caches -----

  // They are a database of the origin, which `indexedDB.databases` leaves out.
  internals.cacheName = '\0caches';
  const cacheParts = () => {
    const asked = (r) => new Promise((resolve, reject) => {
      r.onsuccess = () => resolve(r.result);
      r.onerror = () => reject(r.error);
    });
    const finished = (tx) => new Promise((resolve, reject) => {
      tx.oncomplete = () => resolve();
      tx.onabort = () => reject(tx.error);
    });
    let opened = null;
    const base = () => opened ??= (async () => {
      const r = the('indexedDB').open(internals.cacheName, 1);
      r.onupgradeneeded = () => {
        const db = r.result;
        db.createObjectStore('names', { autoIncrement: true }).createIndex('name', '', { unique: true });
        db.createObjectStore('items', { autoIncrement: true }).createIndex('at', ['cache', 'url']);
      };
      const db = await asked(r);
      db.onversionchange = () => {
        db.close();
        opened = null;
      };
      return db;
    })().catch((e) => {
      opened = null;
      throw e;
    });
    const begin = async (names, mode) => (await base()).transaction(names, mode);
    const range = () => the('IDBKeyRange');
    const requestOf = (r) => (internals.isRequest(r) ? r : new (the('Request'))(r));
    const withoutQuery = (url) => {
      const at = url.indexOf('?');
      return at < 0 ? url : url.slice(0, at);
    };
    // Entries of a cache in order, as `[key, item]`; `request` may be undefined.
    const find = async (items, cache, request, options) => {
      const url = request && beforeHash(request.url);
      if (request && request.method !== 'GET' && !options?.ignoreMethod) return [];
      const search = !!options?.ignoreSearch;
      const only = url === undefined || search ? range().bound([cache], [cache, []]) : range().only([cache, url]);
      const index = items.index('at');
      const [keys, all] = await Promise.all([asked(index.getAllKeys(only)), asked(index.getAll(only))]);
      const found = keys.map((key, i) => [key, all[i]]).sort((a, b) => a[0] - b[0]);
      if (url === undefined) return found;
      const plain = withoutQuery(url);
      return found.filter(([, item]) => {
        if (search && withoutQuery(item.url) !== plain) return false;
        const vary = options?.ignoreVary ? undefined : item.headers.find(([name]) => name === 'vary')?.[1];
        return !vary || vary.split(',').every((name) => {
          name = name.trim();
          return name === '' || new Headers(item.asked).get(name) === request.headers.get(name);
        });
      });
    };
    const responseOf = (item) => internals.received(item.status, item.from, new Headers(item.headers), item.body, item.type,
      item.redirected, item.statusText);
    let idOf;
    class Cache {
      #id;
      constructor(key, id) { guard(key); this.#id = id; }
      static { idOf = (c) => c.#id; }
      async match(request, options) {
        const items = (await begin('items')).objectStore('items');
        const [first] = await find(items, this.#id, requestOf(request), options);
        return first && responseOf(first[1]);
      }
      async matchAll(request, options) {
        const items = (await begin('items')).objectStore('items');
        const all = await find(items, this.#id, request === undefined ? undefined : requestOf(request), options);
        return all.map(([, item]) => responseOf(item));
      }
      async add(request) { return this.addAll([request]); }
      async addAll(requests) {
        const all = Array.from(requests, requestOf);
        for (const r of all) if (r.method !== 'GET' || !/^https?:/.test(r.url)) throw new TypeError('only http requests with GET can be added');
        const responses = await Promise.all(all.map((r) => fetch(r.clone())));
        for (const r of responses) if (!r.ok) throw new TypeError('a request has failed');
        await store(this.#id, await Promise.all(all.map((r, i) => itemOf(r, responses[i]))));
      }
      async put(request, response) {
        request = requestOf(request);
        if (!isA('Response', response)) throw new TypeError('the value is not a Response');
        await store(this.#id, [await itemOf(request, response)]);
      }
      async delete(request, options) {
        const tx = await begin('items', 'readwrite');
        const items = tx.objectStore('items');
        const done = finished(tx);
        const all = await find(items, this.#id, requestOf(request), options);
        for (const [key] of all) items.delete(key);
        await done;
        return all.length > 0;
      }
      async keys(request, options) {
        const items = (await begin('items')).objectStore('items');
        const all = await find(items, this.#id, request === undefined ? undefined : requestOf(request), options);
        return all.map(([, item]) => new (the('Request'))(item.url, { method: item.method, headers: item.asked }));
      }
    }
    const itemOf = async (request, response) => {
      if (request.method !== 'GET' || !/^https?:/.test(request.url)) throw new TypeError('only http requests with GET can be stored');
      if (response.status === 206) throw new TypeError('a part of a response cannot be stored');
      if ((response.headers.get('vary') ?? '').split(',').some((v) => v.trim() === '*')) throw new TypeError('the response varies with everything');
      if (response.bodyUsed) throw new TypeError('the body was used already');
      return {
        url: beforeHash(request.url), method: request.method, asked: [...request.headers],
        status: response.status, statusText: response.statusText, headers: [...response.headers], type: response.type,
        from: response.url, redirected: response.redirected, body: response.body === null ? null : await response.bytes(),
      };
    };
    const store = async (cache, list) => {
      const tx = await begin(['items', 'names'], 'readwrite');
      const items = tx.objectStore('items');
      const done = finished(tx);
      for (const item of list) {
        const request = { url: item.url, method: 'GET', headers: new Headers(item.asked) };
        const old = await find(items, cache, request);
        for (const [key] of old) items.delete(key);
        items.add({ ...item, cache });
      }
      await done;
    };
    const idNamed = (tx, name) => asked(tx.objectStore('names').index('name').getKey(`${name}`));
    class CacheStorage {
      constructor(key) { guard(key); }
      async open(name) {
        const tx = await begin('names', 'readwrite');
        const id = await idNamed(tx, name) ?? await asked(tx.objectStore('names').add(`${name}`));
        return new Cache(only, id);
      }
      async has(name) { return await idNamed(await begin('names'), name) !== undefined; }
      async delete(name) {
        const tx = await begin(['names', 'items'], 'readwrite');
        const done = finished(tx);
        const id = await idNamed(tx, name);
        if (id !== undefined) {
          tx.objectStore('names').delete(id);
          for (const [key] of await find(tx.objectStore('items'), id)) tx.objectStore('items').delete(key);
        }
        await done;
        return id !== undefined;
      }
      async keys() { return asked((await begin('names')).objectStore('names').getAll()); }
      async match(request, options) {
        request = requestOf(request);
        const tx = await begin(['names', 'items']);
        const ids = options?.cacheName === undefined ? await asked(tx.objectStore('names').getAllKeys())
          : [await idNamed(tx, options.cacheName)];
        for (const id of ids) {
          if (id === undefined) continue;
          const [first] = await find(tx.objectStore('items'), id, request, options);
          if (first) return responseOf(first[1]);
        }
        return undefined;
      }
    }
    tag(Cache);
    tag(CacheStorage);
    return { Cache, CacheStorage, caches: new CacheStorage(only) };
  };
  section('Cache CacheStorage', cacheParts);
  section('caches', cacheParts, true);

  // ----- what the user has done -----

  section('UserActivation', () => {
    class UserActivation {
      constructor(key) { guard(key); }
      get hasBeenActive() { return rare(8).activation(0) > 0; }
      get isActive() { return rare(8).activation(0) > 1; }
    }
    tag(UserActivation);
    return { UserActivation, userActivation: new UserActivation(only) };
  });

  // ----- view transitions -----

  // The change happens, and nothing moves.
  section('ViewTransition', () => {
    class ViewTransition {
      #done; #ready; #types;
      constructor(key, update, types) {
        guard(key);
        this.#types = new PageSet(types);
        this.#done = new Promise((resolve) => { native.task(() => resolve(update?.())); });
        this.#ready = this.#done.then(() => {});
        this.#ready.catch(() => {});
      }
      get updateCallbackDone() { return this.#done.then(() => {}); }
      get ready() { return this.#ready; }
      get finished() { return this.#ready; }
      get types() { return this.#types; }
      skipTransition() {}
      waitUntil() {}
    }
    tag(ViewTransition);
    return { ViewTransition };
  });
  define(Document.prototype, {
    startViewTransition(options) {
      const update = typeof options === 'function' ? options : options?.update;
      const f = update === undefined || update === null ? undefined : callbackArg(update);
      return new (the('ViewTransition'))(only, f, typeof options === 'function' ? [] : options?.types ?? []);
    },
  });
