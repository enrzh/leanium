  // ===== prelude_service.js: service workers =====

  // `services` is 1 in a document that may have some, and 2 inside of one. In
  // all others, nothing of this is to be seen: half of it would be worse for a
  // page than none. The host does the work, see `service.rs` here and in the
  // shell; both sides tell each other a word, a number and texts.

  const serviceNames = 'ServiceWorkerContainer ServiceWorkerRegistration ServiceWorker';
  const innerServiceNames = 'ServiceWorkerRegistration ServiceWorker ExtendableEvent ExtendableMessageEvent FetchEvent '
    + 'InstallEvent NotificationEvent Client WindowClient Clients';
  const makeServices = () => {
    const tell = (what, id = 0, texts = [], body = null) => rare(6).service(what, id, texts, body);
    // Questions to the host that have no answer yet.
    const asked = new Map();
    let lastAsked = 0;
    const ask = (what, ...texts) => ownPromise(new Promise((yes, no) => {
      const id = ++lastAsked;
      asked.set(id, { yes, no });
      try {
        tell(what, id, texts);
      } catch (e) {
        asked.delete(id);
        no(e);
      }
    }));
    const absolute = (url) => {
      const to = native.resolve(`${url}`);
      if (to === null) throw new TypeError(`'${url}' is not a valid URL`);
      return beforeHash(to);
    };
    const choice = (name, all, value, fallback) => {
      if (value === undefined) return fallback;
      if (!all.includes(`${value}`)) throw new TypeError(`'${value}' is not a valid value for '${name}'`);
      return `${value}`;
    };

    // ----- workers and registrations, as pages and workers see them -----

    const known = new Map();
    let become;
    class ServiceWorker extends EventTarget {
      #id; #url; #state;
      constructor(key, id, url, state) {
        guard(key);
        super();
        this.#id = id;
        this.#url = url;
        this.#state = state;
        known.set(id, this);
      }
      static {
        become = (worker, state) => {
          if (worker.#state === state) return;
          worker.#state = state;
          if (state === 'redundant') known.delete(worker.#id);
          dispatch(worker, new Event('statechange'), true);
        };
      }
      get scriptURL() { return this.#url; }
      get state() { return this.#state; }
      postMessage(data, options) {
        if (arguments.length === 0) throw new TypeError('1 argument required, but only 0 present');
        work().outgoing(data, options, (...packed) => rare(6).service('post', 0, [this.#id], null, ...each(packed)));
      }
    }
    defineHandlers([ServiceWorker.prototype], ['statechange', 'error']);
    tag(ServiceWorker);
    const workerOf = (id, url, state) => (id === '' ? null : known.get(id) ?? new ServiceWorker(only, id, url, state));

    const registrations = new Map();
    let take;
    class ServiceWorkerRegistration extends EventTarget {
      #id; #scope; #via; #workers = [null, null, null];
      constructor(key, id, scope) {
        guard(key);
        super();
        this.#id = id;
        this.#scope = scope;
      }
      static {
        // `texts`: number, scope, `updateViaCache`, and number, URL and state of
        // the three workers. Without `make`, only one that script has is changed.
        take = (texts, make, gone = false) => {
          const { 0: id, 1: scope, 2: via } = texts;
          let r = registrations.get(id);
          const isNew = r === undefined;
          if (isNew) {
            if (!make) return null;
            registrations.set(id, r = new ServiceWorkerRegistration(only, id, scope));
          }
          r.#via = via;
          const old = r.#workers;
          const states = new Map();
          r.#workers = listMap([3, 6, 9], (i) => {
            const worker = workerOf(texts[i], texts[i + 1], texts[i + 2]);
            if (worker !== null) states.set(worker, texts[i + 2]);
            return worker;
          });
          if (gone) registrations.delete(id);
          const { 0: installing } = r.#workers;
          if (!isNew && installing !== null && !old.includes(installing)) dispatch(r, new Event('updatefound'), true);
          for (const worker of each(old)) if (worker !== null && !states.has(worker)) become(worker, 'redundant');
          for (const { 0: worker, 1: state } of each([...each(states)])) become(worker, state);
          return r;
        };
      }
      get installing() { return this.#workers[0]; }
      get waiting() { return this.#workers[1]; }
      get active() { return this.#workers[2]; }
      get scope() { return this.#scope; }
      get updateViaCache() { return this.#via; }
      async showNotification(title, options = undefined) {
        need(arguments, 1);
        await ask('show', this.#id, String(title), String(options?.body ?? ''), JSON.stringify(options?.data ?? null) ?? 'null');
      }
      async update() { return take(await ask('update', this.#id), true); }
      async unregister() { return (await ask('unregister', this.#id))[0] === '1'; }
    }
    defineHandlers([ServiceWorkerRegistration.prototype], ['updatefound']);
    tag(ServiceWorkerRegistration);

    // What both sides hear.
    const heardBy = (what, id, texts) => {
      if (what === 'changed') return void take(texts, false, id === 1);
      const question = asked.get(id);
      asked.delete(id);
      if (question === undefined) return;
      if (what === 'done') return question.yes(texts);
      const { 0: name, 1: why } = texts;
      question.no(name === 'TypeError' ? new TypeError(why) : new DOMException(why, name));
    };

    if (services === 1) {
      let controller;
      const controls = () => {
        if (controller === undefined) {
          const texts = tell('controller').split('\n');
          controller = texts.length === 3 ? workerOf(...each(texts)) : null;
        }
        return controller;
      };
      let ready = null;
      // Messages wait until the document is parsed, unless script says that it
      // listens.
      let waiting = [];
      let container = null;
      class ServiceWorkerContainer extends EventTarget {
        constructor(key) {
          guard(key);
          super();
          if (document.readyState !== 'loading') this.startMessages();
          else apply(EventTarget.prototype.addEventListener, document, ['DOMContentLoaded', () => this.startMessages(), { once: true }]);
        }
        get controller() { return controls(); }
        get ready() {
          if (ready === null) {
            ready = {};
            ready.promise = new Promise((yes) => { ready.yes = yes; });
            tell('ready');
          }
          return ready.promise;
        }
        async register(url, options) {
          if (arguments.length === 0) throw new TypeError('1 argument required, but only 0 present');
          const to = absolute(typed('TrustedScriptURL', url, 'ServiceWorkerContainer register'));
          const scope = options?.scope === undefined ? '' : absolute(options.scope);
          const type = choice('type', ['classic', 'module'], options?.type, 'classic');
          const via = choice('updateViaCache', ['imports', 'all', 'none'], options?.updateViaCache, 'imports');
          const texts = await ask('register', to, scope, type, via);
          const registration = take(texts, true);
          // Whoever waits for the promise can still listen to this.
          if (texts[12] === 'new') native.task(() => dispatch(registration, new Event('updatefound'), true));
          return registration;
        }
        async getRegistration(url = '') {
          const texts = await ask('get', absolute(url));
          return texts.length === 0 ? undefined : take(texts, true);
        }
        async getRegistrations() {
          const texts = await ask('list');
          const all = [];
          for (let i = 0; i + 12 <= texts.length; i += 12) listPush(all, take(listSlice(texts, i, i + 12), true));
          return freeze(all);
        }
        startMessages() {
          const all = waiting;
          waiting = null;
          if (all !== null) listEach(all, (message) => native.task(() => fire(message)));
        }
      }
      const fire = ({ 0: worker, 1: message }) => work().fireMessage(container, message, { origin: ownOrigin, source: workerOf(...each(worker)) });
      defineHandlers([ServiceWorkerContainer.prototype], ['controllerchange', 'message', 'messageerror']);
      const onmessage = getOwnPropertyDescriptor(ServiceWorkerContainer.prototype, 'onmessage');
      defineProperty(ServiceWorkerContainer.prototype, 'onmessage', {
        ...onmessage,
        set(value) {
          apply(onmessage.set, this, [value]);
          this.startMessages();
        },
      });
      tag(ServiceWorkerContainer);
      container = new ServiceWorkerContainer(only);
      return {
        ServiceWorker, ServiceWorkerRegistration, ServiceWorkerContainer, container,
        note(what, id, texts, body, value, ports) {
          if (what === 'ready') return void ready?.yes(take(texts, true));
          if (what === 'controller') {
            controller = texts.length === 3 ? workerOf(...each(texts)) : null;
            return void dispatch(container, new Event('controllerchange'), true);
          }
          if (what !== 'message') return heardBy(what, id, texts);
          if (value === undefined) return dispatch(container, new (the('MessageEvent'))('messageerror'), true);
          const message = [texts, work().incoming(value, ports)];
          if (waiting === null) fire(message);
          else listPush(waiting, message);
        },
      };
    }

    // ----- inside of a service worker -----

    let run;
    class ExtendableEvent extends Event {
      #count = 0; #failed = null; #done = null;
      static {
        // Dispatches one and calls `done` with what went wrong, if anything,
        // when all that it was to wait for is over.
        run = (event, done, after) => {
          event.#done = done;
          event.#count = 1;
          dispatch(window, event, true);
          after?.();
          event.#leave();
        };
      }
      waitUntil(promise) {
        if (this.#done === null) throw new DOMException('the event is over', 'InvalidStateError');
        this.#count++;
        whenSettled(whenSettled(Promise.resolve(promise), () => {}, (e) => { this.#failed ??= show(e); }), () => this.#leave());
      }
      #leave() {
        if (--this.#count > 0) return;
        const done = this.#done;
        this.#done = null;
        done(this.#failed);
      }
    }
    tag(ExtendableEvent);
    class InstallEvent extends ExtendableEvent {}
    tag(InstallEvent);
    class ExtendableMessageEvent extends ExtendableEvent {
      #init;
      constructor(type, init) {
        super(type, init);
        this.#init = init ?? {};
      }
      get data() { return this.#init.data ?? null; }
      get origin() { return this.#init.origin ?? ''; }
      get lastEventId() { return ''; }
      get source() { return this.#init.source ?? null; }
      get ports() { return this.#init.ports ?? freeze([]); }
    }
    tag(ExtendableMessageEvent);
    let respondsWith;
    class FetchEvent extends ExtendableEvent {
      #init; #reply = null; #answered = false;
      constructor(type, init) {
        super(type, init);
        the('Request');
        if (!internals.isRequest(init?.request)) throw new TypeError("'request' is not a Request");
        this.#init = init;
      }
      static {
        // `reply` takes the promise for the response, during the dispatch only.
        respondsWith = (event, reply) => { event.#reply = reply; return event.#answered; };
      }
      get request() { return this.#init.request; }
      get clientId() { return this.#init.clientId ?? ''; }
      get resultingClientId() { return this.#init.resultingClientId ?? ''; }
      get replacesClientId() { return ''; }
      get preloadResponse() { return Promise.resolve(undefined); }
      get isReload() { return !!this.#init.isReload; }
      respondWith(response) {
        if (this.#reply === null || this.#answered) throw new DOMException('there is an answer already, or it is too late for one', 'InvalidStateError');
        this.#answered = true;
        this.stopImmediatePropagation();
        this.waitUntil(this.#reply(Promise.resolve(response)));
      }
    }
    tag(FetchEvent);

    // Answers that are on their way: what to do when the host wants more of one.
    // Each time it takes one piece of at most this size, so nothing piles up
    // there.
    const sending = new Map();
    const PIECE = 1 << 20;
    const reply = async (id, answer) => {
      let response;
      let body;
      let parts;
      try {
        response = await answer;
        if (!isA('Response', response)) throw new TypeError('respondWith() was not given a Response');
        if (response.bodyUsed || internals.bodyOf(response).stream?.locked) throw new TypeError('the body of the response was used already');
        body = internals.bodyOf(response);
        parts = internals.partsOf(response);
      } catch (e) {
        native.log(3, `the service worker has no answer: ${show(e)}`);
        return tell('refuse', id);
      }
      const room = () => new Promise((resolve) => sending.set(id, resolve));
      let more = room();
      // Whether somebody wants what comes after it.
      const pass = async (view) => {
        const bytes = ArrayBuffer.isView(view) ? new Uint8Array(view.buffer, view.byteOffset, view.byteLength) : new Uint8Array(view);
        for (let at = 0; at < bytes.length; at += PIECE) {
          if (!await more) return false;
          more = room();
          tell('chunk', id, [], bytes.subarray(at, at + PIECE));
        }
        return true;
      };
      tell('respond', id, parts);
      const type = parts[2];
      if (type === 'opaque' || type === 'opaqueredirect' || type === 'error') return void sending.delete(id);
      try {
        if (!body.stream) {
          internals.use(response);
          if (body.bytes !== null && !await pass(body.bytes)) return;
        } else {
          const reader = body.stream.getReader();
          for (;;) {
            const { done, value } = await reader.read();
            if (done) break;
            if (!await pass(value)) return void whenSettled(reader.cancel(), undefined, () => {});
          }
        }
        tell('end', id, ['1']);
      } catch (e) {
        tell('end', id, ['']);
      } finally {
        sending.delete(id);
      }
    };
    const onFetch = (id, texts, body) => {
      const [url, method, mode, credentials, redirect, cache, destination, referrer, referrerPolicy, integrity,
        clientId, resultingClientId, isReload, ...headers] = each(texts);
      const pairs = [];
      for (let i = 0; i + 1 < headers.length; i += 2) listPush(pairs, [headers[i], headers[i + 1]]);
      the('Request');
      const request = internals.asked(id, url, method, pairs, body, { mode, credentials, redirect, cache, destination, referrer, referrerPolicy, integrity });
      const event = new FetchEvent('fetch', { request, clientId, resultingClientId, isReload: isReload === '1', cancelable: true });
      respondsWith(event, (answer) => reply(id, answer));
      run(event, () => tell('settled', id, ['1']), () => {
        if (!respondsWith(event, null)) tell('pass', id);
      });
    };

    class Client {
      #fields;
      constructor(key, fields) {
        if (key !== heir) guard(key);
        this.#fields = fields;
      }
      get id() { return this.#fields[0]; }
      get url() { return this.#fields[1]; }
      get frameType() { return this.#fields[2]; }
      get type() { return 'window'; }
      postMessage(data, options) {
        if (arguments.length === 0) throw new TypeError('1 argument required, but only 0 present');
        work().outgoing(data, options, (...packed) => rare(6).service('post', 0, [this.#fields[0]], null, ...each(packed)));
      }
    }
    tag(Client);
    class NotificationEvent extends ExtendableEvent {
      #notification;
      constructor(type, init) {
        super(type, init);
        this.#notification = init.notification;
      }
      get notification() { return this.#notification; }
      get action() { return ''; }
    }
    tag(NotificationEvent);
    class WindowClient extends Client {
      #id;
      #visible;
      constructor(key, fields) {
        guard(key);
        super(heir, fields);
        this.#id = fields[0];
        this.#visible = fields[3] === '1';
      }
      get visibilityState() { return this.#visible ? 'visible' : 'hidden'; }
      get focused() { return this.#visible; }
      async focus() { return clientOf(await ask('focus', this.#id)); }
      async navigate(url) {
        need(arguments, 1);
        return clientOf(await ask('navigate', this.#id, String(url)));
      }
    }
    tag(WindowClient);
    const clientOf = (fields) => (fields.length === 4 ? new WindowClient(only, fields) : null);
    class Clients {
      constructor(key) { guard(key); }
      async get(id) { return clientOf(await ask('client', `${id}`)) ?? undefined; }
      async matchAll(options) {
        const type = choice('type', ['window', 'worker', 'sharedworker', 'all'], options?.type, 'window');
        if (type !== 'window' && type !== 'all') return [];
        const texts = await ask('clients', options?.includeUncontrolled ? '1' : '');
        const all = [];
        for (let i = 0; i + 4 <= texts.length; i += 4) listPush(all, clientOf(listSlice(texts, i, i + 4)));
        return all;
      }
      async openWindow(url) {
        need(arguments, 1);
        return clientOf(await ask('open', '', String(url)));
      }
      async claim() { await ask('claim'); }
    }
    tag(Clients);

    // Bodies that script may not see stay with the host. A cache keeps the name
    // of one, if there is room for it.
    internals.keepVeil = (veil) => {
      if (veil === undefined || veil === '') return '';
      const name = `k${the('crypto').randomUUID()}`;
      return whenSettled(ask('keep', `${veil}`, name), () => name);
    };
    let registration = null;
    let own = '';
    const settled = (id) => (why) => tell('settled', id, why === null ? ['1'] : ['', why]);
    return {
      ServiceWorker, ServiceWorkerRegistration, ExtendableEvent, ExtendableMessageEvent, FetchEvent, InstallEvent,
      NotificationEvent, Client, WindowClient, Clients,
      scope: {
        get registration() { return registration; },
        get serviceWorker() { return known.get(own) ?? null; },
        async skipWaiting() { await ask('skip'); },
      },
      clients: new Clients(only),
      // The registration, and the number of the worker itself.
      born(texts) {
        own = texts[12];
        registration = take(texts, true);
      },
      note(what, id, texts, body, value, ports) {
        switch (what) {
          case 'ran': return void tell('ran', id, [heard.fetch === undefined ? '' : '1']);
          case 'install': return void run(new InstallEvent('install'), settled(id));
          case 'activate': return void run(new ExtendableEvent('activate'), settled(id));
          case 'notificationclick': {
            const notification = { title: texts[0], body: texts[1], data: JSON.parse(texts[2]), close() {} };
            return void run(new NotificationEvent(what, { notification }), settled(id));
          }
          case 'fetch': return onFetch(id, texts, body);
          case 'sweep':
            the('caches');
            return void internals.veilNames()((names) => tell('swept', 0, names), () => {});
          case 'more': case 'stop': return void sending.get(id)?.(what === 'more');
          case 'message': {
            if (value === undefined) return void run(new ExtendableMessageEvent('messageerror', {origin:ownOrigin}), settled(id));
            const message = work().incoming(value, ports);
            const init = { data: message.data, ports: freeze([...each(message.ports)]), origin: ownOrigin, source: clientOf(texts) };
            return void run(new ExtendableMessageEvent('message', init), settled(id));
          }
          default: return heardBy(what, id, texts);
        }
      },
    };
  };
  let serviceParts;
  const service = () => serviceParts ??= makeServices();
  lazy(`${serviceNames} ExtendableEvent ExtendableMessageEvent FetchEvent InstallEvent NotificationEvent Client WindowClient Clients`, (name) => service()[name]);
  const addServices = (proto) => define(proto, { get serviceWorker() { checkNavigator(this); return service().container; } });
  // Leaves a document only the names that mean something there.
  const settleServices = () => {
    for (const name of each(innerServiceNames.split(' '))) if (services !== 1 || !serviceNames.includes(name)) delete window[name];
    if (services !== 1) delete window.ServiceWorkerContainer;
    // One that the snapshot has already.
    else if (values.Navigator !== undefined) addServices(values.Navigator.prototype);
  };
  // Makes the global object of a worker, without what is for others, that of a
  // service worker.
  const enterService = (make, scope, about) => {
    for (const name of each(['XMLHttpRequest', 'XMLHttpRequestEventTarget', 'XMLHttpRequestUpload'])) delete window[name];
    const parts = service();
    setPrototypeOf(window, make('ServiceWorkerGlobalScope', setPrototypeOf(parts.scope, scope)));
    expose('clients', parts.clients);
    defineHandlers([window], ['install', 'activate', 'fetch', 'notificationclick']);
    parts.born(about.split('\n'));
  };
