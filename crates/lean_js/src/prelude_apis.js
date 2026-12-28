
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
    const queues = listFlatMap(levels, () => [new Set(), new Set()]);
    const queueOf = (task) => queues[(task.level ?? priorities.get(task.signal) ?? 1) * 2 + (task.isNew ? 1 : 0)];
    let current = null;
    let since = 0;
    const running = () => (since === run() ? current : null);
    const next = () => {
      for (const queue of each(queues)) {
        for (const task of each(queue)) {
          queue.delete(task);
          task.leave?.();
          const before = running();
          current = task;
          since = run();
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
        const all = [...each(pageSequence(signals))];
        const { priority = 'user-visible' } = options ?? {};
        const signal = setPrototypeOf(internals.anySignal(each(all)), TaskSignal.prototype);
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
      for (const queue of each(queues)) {
        for (const task of each(queue)) {
          if (task.signal !== signal || task.level !== undefined) continue;
          queue.delete(task);
          listPush(moved, task);
        }
      }
      priorities.set(signal, level);
      for (const task of each(moved)) queueOf(task).add(task);
      dispatch(signal, new TaskPriorityChangeEvent('prioritychange', { previousPriority: levels[old] }), true);
    };
    class TaskController extends AbortController {
      #changing = 0;
      constructor(init) {
        super();
        const level = levelOf(init?.priority ?? 'user-visible');
        priorities.set(setPrototypeOf(this.signal, TaskSignal.prototype), level);
      }
      setPriority(priority) {
        const level = levelOf(priority);
        if (this.#changing === run()) throw new DOMException('the priority is being changed', 'NotAllowedError');
        this.#changing = run();
        try {
          change(this.signal, level);
        } finally {
          this.#changing = 0;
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
          add({ resolve, reject, signal: running()?.signal, level: running()?.level, isNew: false }, 0);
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
      get index() { return listIndexOf(steps.list, this.#entry); }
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
        listPush((this.#handlers ??= []), handler === undefined ? () => {} : callbackArg(handler));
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
    const quiet = (promise) => { whenSettled(promise, undefined, () => {}); return promise; };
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
      const all = listMap(handlers, (f) => {
        try {
          return f();
        } catch (e) {
          return Promise.reject(e);
        }
      });
      whenSettled(Promise.all(all), () => settle(mine), (e) => settle(mine, e, true));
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
      entries() { return listMap(steps.list, shown); }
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
          const i = listFindIndex(list, (e) => shown(e).key === `${key}`);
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
    for (const cls of each([Navigation, NavigationHistoryEntry, NavigationDestination, NavigateEvent, NavigationTransition])) tag(cls);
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
    for (const name of each(['TrustedHTML', 'TrustedScript', 'TrustedScriptURL'])) {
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
          const [input, ...more] = each(args);
          const out = apply(f, undefined, [`${input}`, ...each(more)]);
          return new kinds[kind](only, out === null || out === undefined ? '' : `${out}`);
        };
      }
      createHTML(input, ...more) { return make(this, 'createHTML', 'TrustedHTML', [input, ...each(more)]); }
      createScript(input, ...more) { return make(this, 'createScript', 'TrustedScript', [input, ...each(more)]); }
      createScriptURL(input, ...more) { return make(this, 'createScriptURL', 'TrustedScriptURL', [input, ...each(more)]); }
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
        for (const rule of each(['createHTML', 'createScript', 'createScriptURL'])) {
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
      return (other ?? internals).admitted(kind, value, sink);
    };
    internals.judged = (kind, value, sink) => {
      const rule = defaultPolicy === null ? undefined : ruleOf(defaultPolicy, rules[kind]);
      const text = rule === undefined ? null : apply(rule, undefined, [value, kind, sink]) ?? null;
      if (text !== null) return `${text}`;
      rare(8).typesViolated(sink, value);
      if (rare(8).typesLevel() !== 1) throw new TypeError(`this document requires ${kind} for '${sink}'`);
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
        return known && rare(8).isHandler(name) ? ['TrustedScript', `Element ${name}`] : undefined;
      }
      if (localName === 'script') {
        if (namespaceURI === XHTML && ns === null && name === 'src') return ['TrustedScriptURL', 'HTMLScriptElement src'];
        if (namespaceURI === SVG && (ns === null || ns === XLINK) && name === 'href') return ['TrustedScriptURL', 'SVGScriptElement href'];
      }
      if (localName === 'iframe' && namespaceURI === XHTML && ns === null && name === 'srcdoc') return ['TrustedHTML', 'HTMLIFrameElement srcdoc'];
      return undefined;
    };
    // The checks are in the functions that take the text, which ask here: the
    // native ones by `policy::admit`, for the document of the element.
    internals.typedSink = (kind, value, sink) => compliant(kind === 0 ? 'TrustedHTML' : 'TrustedScript', value, sink);
    // `ns` is undefined for `setAttribute`, with a name in any case.
    internals.typedAttribute = (element, ns, name, value) => {
      if (ns === undefined) {
        if (apply(spaceOf, element, []) === XHTML) name = apply(toLowerCase, name, []);
      } else name = apply(cut, name, [apply(indexOf, name, [':']) + 1]);
      const found = kindOf(element, ns === undefined || ns === '' ? null : ns, name);
      return found === undefined ? value : compliant(found[0], value, found[1]);
    };
    internals.typedParts = (parts, sink, it) => {
      let trusted = true;
      let text = '';
      for (let i = 0; i < parts.length; i++) {
        const known = textIn('TrustedHTML', parts[i]);
        if (known === undefined) trusted = false;
        text += known ?? `${parts[i]}`;
      }
      return trusted ? text : compliant('TrustedHTML', text, sink, it);
    };
    // `Function` of nothing but trusted types makes trusted code, which V8 does
    // not tell: it only shows the whole text.
    const makers = [];
    let guarded = false;
    // It may have been stopped half-way, and goes on from there. Until it is
    // through, code made of trusted types is refused like any other.
    const guardFunctions = () => {
      if (guarded) return;
      const kinds = [[Function, 'function'], [async function () {}, 'async function'], [function* () {}, 'function*'], [async function* () {}, 'async function*']];
      for (let k = 0; k < 4; k++) {
        if (makers[k] !== undefined) {
          defineProperty(makers[k].prototype, 'constructor', { value: makers[k] });
          continue;
        }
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
        makers[k] = made;
        defineProperty(prototype, 'constructor', { value: made });
      }
      expose('Function', makers[0]);
      guarded = true;
    };
    internals.guardFunctions = () => {
      // The page may have made one of these properties so that it stays.
      try { guardFunctions(); } catch { guarded = true; }
    };
    return { ...kinds, TrustedTypePolicy, TrustedTypePolicyFactory, trustedTypes: new TrustedTypePolicyFactory(only) };
  });

  // ----- caches -----

  // They are a database of the origin, which `indexedDB.databases` leaves out.
  internals.cacheName = '\0caches';
  const { next: goOn, throw: goWrong } = getPrototypeOf(function* () {}).prototype;
  const cacheParts = () => {
    const Headers = the('Headers');
    // Work that waits is a generator, and it yields functions that are given what to do then,
    // or promises. `await` would ask a promise for its constructor, and what comes out of one
    // is asked for `then`: a page could have put a getter there and get what is inside. So
    // only what is for the page is ever in a promise.
    const run = (work) => (done, failed) => {
      const step = (how, value) => {
        let at;
        try {
          at = apply(how, work, [value]);
        } catch (e) {
          return failed(e);
        }
        if (at.done) return done(at.value);
        const good = (v) => step(goOn, v), bad = (e) => step(goWrong, e);
        try {
          if (typeof at.value === 'function') at.value(good, bad);
          else whenSettled(Promise.resolve(at.value), good, bad);
        } catch (e) {
          bad(e);
        }
      };
      step(goOn);
    };
    const flow = (f) => (...args) => run(apply(f, undefined, args));
    const promised = (f, self) => new Promise((resolve, reject) => { run(f(self))(resolve, reject); });
    // Only heard if it is waited for at once.
    const asked = (r) => (done, failed) => {
      r.onsuccess = () => done(r.result);
      r.onerror = () => failed(r.error);
    };
    // This also later.
    const finished = (tx) => {
      let end, tell;
      const ends = (how) => { end = how; tell?.(); };
      tx.oncomplete = () => ends({ good: true });
      tx.onabort = () => ends({ good: false, why: tx.error });
      return (done, failed) => {
        tell = () => { if (end.good) done(); else failed(end.why); };
        if (end) tell();
      };
    };
    const open = flow(function* () {
      const r = the('indexedDB').open(internals.cacheName, 2);
      r.onupgradeneeded = (e) => {
        const db = r.result;
        if (e.oldVersion < 1) {
          db.createObjectStore('names', { autoIncrement: true }).createIndex('name', '', { unique: true });
          db.createObjectStore('items', { autoIncrement: true }).createIndex('at', ['cache', 'url']);
        }
        r.transaction.objectStore('items').createIndex('veil', 'veil');
      };
      return yield asked(r);
    });
    // The database, and those that wait for it.
    let opened = null, waiting = null;
    const base = (done, failed) => {
      if (opened !== null) return done(opened);
      if (waiting !== null) return void listPush(waiting, { done, failed });
      waiting = [{ done, failed }];
      const theirs = () => {
        const all = waiting;
        waiting = null;
        return all;
      };
      open()((db) => {
        opened = db;
        db.onversionchange = () => {
          db.close();
          opened = null;
        };
        for (const one of each(theirs())) one.done(db);
      }, (e) => { for (const one of each(theirs())) one.failed(e); });
    };
    const begin = flow(function* (names, mode) { return (yield base).transaction(names, mode); });
    const range = () => the('IDBKeyRange');
    // `isRequest` comes with the class, which is made when it is first asked for.
    const requestOf = (r) => {
      const Request = the('Request');
      return internals.isRequest(r) ? r : new Request(r);
    };
    const withoutQuery = (url) => {
      const at = url.indexOf('?');
      return at < 0 ? url : url.slice(0, at);
    };
    // Entries of a cache in order, as `[key, item]`; `request` may be undefined.
    const find = flow(function* (items, cache, request, options) {
      const url = request && beforeHash(request.url);
      if (request && request.method !== 'GET' && !options?.ignoreMethod) return [];
      const search = !!options?.ignoreSearch;
      const only = url === undefined || search ? range().bound([cache], [cache, []]) : range().only([cache, url]);
      const index = items.index('at');
      const keys = yield asked(index.getAllKeys(only));
      const all = yield asked(index.getAll(only));
      const found = listSort(listMap(keys, (key, i) => [key, all[i]]), (a, b) => a[0] - b[0]);
      if (url === undefined) return found;
      const plain = withoutQuery(url);
      return listFilter(found, ({ 1: item }) => {
        if (search && withoutQuery(item.url) !== plain) return false;
        const vary = options?.ignoreVary ? undefined : listFind(item.headers, ({ 0: name }) => name === 'vary')?.[1];
        return !vary || listEvery(vary.split(','), (name) => {
          name = name.trim();
          return name === '' || new Headers(walkPairs(item.asked)).get(name) === request.headers.get(name);
        });
      });
    });
    const responseOf = (item) => internals.received(item.status, item.from, new Headers(walkPairs(item.headers)), item.body, item.type,
      item.redirected, item.statusText, item.veil);
    let idOf;
    class Cache {
      #id;
      constructor(key, id) { guard(key); this.#id = id; }
      static { idOf = (c) => c.#id; }
      match(request, options) {
        return promised(function* (self) {
          const items = (yield begin('items')).objectStore('items');
          const { 0: first } = yield find(items, idOf(self), requestOf(request), options);
          return first && responseOf(first[1]);
        }, this);
      }
      matchAll(request, options) {
        return promised(function* (self) {
          const items = (yield begin('items')).objectStore('items');
          const all = yield find(items, idOf(self), request === undefined ? undefined : requestOf(request), options);
          return listMap(all, ({ 1: item }) => responseOf(item));
        }, this);
      }
      add(request) { return promised(addAll, { self: this, requests: [request] }); }
      addAll(requests) { return promised(addAll, { self: this, requests }); }
      put(request, response) {
        return promised(function* (self) {
          request = requestOf(request);
          if (!isA('Response', response)) throw new TypeError('the value is not a Response');
          yield store(idOf(self), [itemOf(request, response)]);
        }, this);
      }
      delete(request, options) {
        return promised(function* (self) {
          const tx = yield begin('items', 'readwrite');
          const items = tx.objectStore('items');
          const done = finished(tx);
          const all = yield find(items, idOf(self), requestOf(request), options);
          for (const { 0: key } of each(all)) items.delete(key);
          yield done;
          unveil(listMap(all, ({ 1: item }) => item));
          return all.length > 0;
        }, this);
      }
      keys(request, options) {
        return promised(function* (self) {
          const items = (yield begin('items')).objectStore('items');
          const all = yield find(items, idOf(self), request === undefined ? undefined : requestOf(request), options);
          return listMap(all, ({ 1: item }) => new (the('Request'))(item.url, { method: item.method, headers: walkPairs(item.asked) }));
        }, this);
      }
    }
    const addAll = function* ({ self, requests }) {
      const id = idOf(self);
      const all = Array.from(requests, requestOf);
      for (const r of each(all)) if (r.method !== 'GET' || !/^https?:/.test(r.url)) throw new TypeError('only http requests with GET can be added');
      const responses = yield Promise.all(listMap(all, (r) => fetch(r.clone())));
      for (const r of each(responses)) if (!r.ok) throw new TypeError('a request has failed');
      yield store(id, listMap(all, (r, i) => itemOf(r, responses[i])));
    };
    const itemOf = flow(function* (request, response) {
      if (request.method !== 'GET' || !/^https?:/.test(request.url)) throw new TypeError('only http requests with GET can be stored');
      if (response.status === 206) throw new TypeError('a part of a response cannot be stored');
      if (listSome((response.headers.get('vary') ?? '').split(','), (v) => v.trim() === '*')) throw new TypeError('the response varies with everything');
      if (response.bodyUsed) throw new TypeError('the body was used already');
      return {
        url: beforeHash(request.url), method: request.method, asked: [...each(request.headers)],
        status: response.status, statusText: response.statusText, headers: [...each(response.headers)], type: response.type,
        from: response.url, redirected: response.redirected,
        // Only a service worker can have the browser keep what nobody may read.
        veil: response.type === 'opaque' ? (yield internals.keepVeil?.(internals.veilOf(response))) ?? '' : '',
        body: response.body === null ? null : yield response.bytes(),
      };
    });
    // Has the browser forget the bodies of entries that are gone for good. What is
    // missed here goes when a worker starts after the next start of the browser.
    const unveil = (items) => {
      const names = listFilter(listMap(items, (item) => item.veil), (name) => name);
      if (names.length > 0 && services !== 0) rare(6).service('drop', 0, names, null);
    };
    // Gives the names of all that caches still have to `done`.
    internals.veilNames = flow(function* () {
      const index = (yield begin('items')).objectStore('items').index('veil');
      return yield (done, failed) => {
        const names = [];
        const r = index.openKeyCursor(range().lowerBound('', true));
        asked(r)((cursor) => {
          if (cursor === null) return done(names);
          listPush(names, cursor.key);
          cursor.continue();
        }, failed);
      };
    });
    // Has all of this done at once, and tells what has come of each.
    const settled = (all) => (done) => {
      const out = listMap(all, () => null);
      let left = all.length;
      if (left === 0) return done(out);
      const ends = (i, how) => {
        out[i] = how;
        if (--left === 0) done(out);
      };
      for (let i = 0; i < all.length; i++) all[i]((value) => ends(i, { good: true, value }), (why) => ends(i, { good: false, why }));
    };
    // Takes the items as they are made. If not all of them can be stored, nothing
    // changes, and what the browser has kept for them goes again.
    const store = flow(function* (cache, made) {
      const results = yield settled(made);
      const list = listMap(listFilter(results, (r) => r.good), (r) => r.value);
      try {
        const bad = listFind(results, (r) => !r.good);
        if (bad) throw bad.why;
        yield replace(cache, list);
      } catch (e) {
        unveil(list);
        throw e;
      }
    });
    const replace = flow(function* (cache, list) {
      const tx = yield begin(['items', 'names'], 'readwrite');
      const items = tx.objectStore('items');
      const done = finished(tx);
      const gone = [];
      try {
        for (const item of each(list)) {
          const request = { url: item.url, method: 'GET', headers: new Headers(walkPairs(item.asked)) };
          for (const { 0: key, 1: old } of each(yield find(items, cache, request))) {
            items.delete(key);
            listPush(gone, old);
          }
          items.add({ ...item, cache });
        }
      } catch (e) {
        // Half of it is not to happen either.
        try { tx.abort(); } catch { /* it has ended already */ }
        throw e;
      }
      yield done;
      // Not before: without the new ones, the old ones are still there.
      unveil(gone);
    });
    const idNamed = (tx, name) => asked(tx.objectStore('names').index('name').getKey(`${name}`));
    class CacheStorage {
      constructor(key) { guard(key); }
      open(name) {
        return promised(function* () {
          const tx = yield begin('names', 'readwrite');
          const id = (yield idNamed(tx, name)) ?? (yield asked(tx.objectStore('names').add(`${name}`)));
          return new Cache(only, id);
        });
      }
      has(name) { return promised(function* () { return (yield idNamed(yield begin('names'), name)) !== undefined; }); }
      delete(name) {
        return promised(function* () {
          const tx = yield begin(['names', 'items'], 'readwrite');
          const done = finished(tx);
          const id = yield idNamed(tx, name);
          const gone = [];
          if (id !== undefined) {
            tx.objectStore('names').delete(id);
            for (const { 0: key, 1: item } of each(yield find(tx.objectStore('items'), id))) {
              tx.objectStore('items').delete(key);
              listPush(gone, item);
            }
          }
          yield done;
          unveil(gone);
          return id !== undefined;
        });
      }
      keys() { return promised(function* () { return yield asked((yield begin('names')).objectStore('names').getAll()); }); }
      match(request, options) {
        return promised(function* () {
          request = requestOf(request);
          const tx = yield begin(['names', 'items']);
          const ids = options?.cacheName === undefined ? yield asked(tx.objectStore('names').getAllKeys())
            : [yield idNamed(tx, options.cacheName)];
          for (const id of each(ids)) {
            if (id === undefined) continue;
            const { 0: first } = yield find(tx.objectStore('items'), id, request, options);
            if (first) return responseOf(first[1]);
          }
          return undefined;
        });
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

  const { setTimeout: viewTimeout, clearTimeout: clearViewTimeout } = window;
  let activeView = null;
  section('ViewTransition', () => {
    class ViewTransition {
      static { internals.stopView = () => activeView?.#skip('AbortError'); }
      #done = Promise.withResolvers(); #ready = Promise.withResolvers(); #end = Promise.withResolvers(); #types;
      #updated = false; #waiting = 0; #running = false; #timer;
      constructor(key, update, types) {
        guard(key);
        this.#types = new PageSet(each(types));
        whenSettled(this.#done.promise, undefined, () => {});
        whenSettled(this.#end.promise, undefined, () => {});
        activeView?.#skip('AbortError');
        activeView = this;
        native.task(() => {
          if (activeView === this) {
            if (internals.viewHidden) this.#skip('AbortError');
            else if (!native.viewTransition('old')) this.#skip('InvalidStateError');
            else if (activeView === this) this.#timer = viewTimeout(() => this.#skip('TimeoutError'), 4000);
          }
          let result;
          try { result = Promise.resolve(update?.()); }
          catch (e) { this.#failed(e); return; }
          whenSettled(result, () => this.#changed(), (e) => this.#failed(e));
        });
      }
      #failed(e) {
        this.#done.reject(e);
        this.#ready.reject(e);
        this.#end.reject(e);
        this.#release();
      }
      #changed() {
        this.#updated = true;
        this.#done.resolve();
        if (activeView !== this) { this.#end.resolve(); return; }
        clearViewTimeout(this.#timer);
        const running = native.viewTransition('new');
        if (running === undefined) { this.#skip('InvalidStateError'); return; }
        this.#running = running;
        this.#ready.resolve();
        const start = native.now();
        const tick = () => {
          if (activeView !== this) return;
          if (this.#running) this.#running = native.viewTransition('frame', native.now() - start);
          if (!this.#running && !this.#waiting) {
            this.#release();
            this.#end.resolve();
          } else if (this.#running) nextFrame(tick);
        };
        this.#timer = viewTimeout(() => this.#skip('TimeoutError'), 30000);
        if (running) nextFrame(tick);
        else native.task(tick);
      }
      #release() {
        if (activeView !== this) return;
        activeView = null;
        clearViewTimeout(this.#timer);
        native.viewTransition('end');
      }
      #skip(name) {
        if (activeView !== this) return;
        this.#release();
        this.#ready.reject(new DOMException('The view transition was skipped', name));
        if (this.#updated) this.#end.resolve();
      }
      get updateCallbackDone() { return this.#done.promise; }
      get ready() { return this.#ready.promise; }
      get finished() { return this.#end.promise; }
      get types() { return this.#types; }
      skipTransition() { this.#skip('AbortError'); }
      waitUntil(promise) {
        if (activeView !== this) return;
        ++this.#waiting;
        const settled = () => {
          if (!--this.#waiting && this.#updated && !this.#running && activeView === this) {
            this.#release();
            this.#end.resolve();
          }
        };
        whenSettled(Promise.resolve(promise), settled, settled);
      }
    }
    tag(ViewTransition);
    return { ViewTransition };
  });
  define(Document.prototype, {
    get activeViewTransition() { return activeView; },
    startViewTransition(options) {
      const update = typeof options === 'function' ? options : options?.update;
      const f = update === undefined || update === null ? undefined : callbackArg(update);
      return new (the('ViewTransition'))(only, f, typeof options === 'function' ? [] : options?.types ?? []);
    },
  });
