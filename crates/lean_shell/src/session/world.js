// Extensions in a page: a world of its own for the scripts of each, and what
// they ask the browser for. Only a document that an extension is about has this.
//
// A world is a context of V8 with nothing but the language, see `native.world`.
// Script in it sees the page through proxies. What is behind them are the
// functions of the interfaces as they were before any script of the page, so
// what the page does to its own objects changes nothing there; what a script
// adds to a node, only its own world sees.
//
// The rule that keeps the page out: nothing that was made in a world gets to a
// function of the page. `out` hands over primitives, objects of the page, and
// copies made of the page's own objects. With one object of the world the page
// would have its `Function`, and with that the extension.
//
// `page` below is the other half, in the realm of the page. `inside` and `makeApi` are
// taken as text and run in the world. A page of the extension itself gets
// `makeApi` as it is, as there is nobody to keep out.
(function (what, text) {
  'use strict';

  // ----- the interfaces of extensions, in either realm -----

  // `say` sends an object to the browser, `hear` takes one from it.
  const makeApi = function (say, log, config) {
    const waiting = new Map();
    const ports = new Map();
    let last = 0;
    let lastError;
    const send = (message) => {
      const text = JSON.stringify({ ...message, x: config.id });
      if (text.length > 1000000) throw new Error('the message is too long');
      say(text);
    };
    const ask = (name, args) => new Promise((done, failed) => {
      const n = ++last;
      waiting.set(n, { done, failed });
      try {
        send({ do: 'call', n, name, args });
      } catch (e) {
        waiting.delete(n);
        failed(e);
      }
    });
    // With a function as the last argument, that gets the result.
    const call = (name, args, back) => {
      const result = ask(name, args);
      if (typeof back !== 'function') return result;
      result.then((value) => back(value), (error) => {
        lastError = { message: String(error?.message ?? error) };
        try { back(); } finally { lastError = undefined; }
      }).catch((e) => log(String(e?.stack ?? e)));
      return undefined;
    };
    const method = (name, count = 9) => (...args) => {
      const back = typeof args.at(-1) === 'function' ? args.pop() : undefined;
      while (args.length > 0 && args.at(-1) === undefined) args.pop();
      return call(name, args.slice(0, count), back);
    };
    const events = new Map();
    const event = (name) => {
      const heard = new Set();
      events.set(name, heard);
      return {
        addListener(f) {
          if (typeof f !== 'function') throw new TypeError('a listener is a function');
          if (heard.size === 0 && name !== undefined) send({ do: 'listen', name });
          heard.add(f);
        },
        removeListener(f) { heard.delete(f); },
        hasListener: (f) => heard.has(f),
        hasListeners: () => heard.size > 0,
      };
    };
    const fire = (heard, args) => {
      const results = [];
      for (const f of [...heard ?? []]) {
        try { results.push(f(...args)); } catch (e) { log(String(e?.stack ?? e)); }
      }
      return results;
    };
    const makePort = (id, name, sender) => {
      const own = { said: new Set(), gone: new Set() };
      const listeners = (all) => ({
        addListener(f) { all.add(f); }, removeListener(f) { all.delete(f); },
        hasListener: (f) => all.has(f), hasListeners: () => all.size > 0,
      });
      let open = true;
      const port = {
        name, sender,
        onMessage: listeners(own.said), onDisconnect: listeners(own.gone),
        postMessage(message) {
          if (!open) throw new Error('the port is closed');
          send({ do: 'post', port: id, value: message });
        },
        disconnect() {
          if (!open) return;
          open = false;
          ports.delete(id);
          send({ do: 'close', port: id });
        },
      };
      ports.set(id, { port, own, end() { open = false; ports.delete(id); fire(own.gone, [port]); } });
      return port;
    };
    const area = (name) => ({
      get: method('storage.' + name + '.get'), set: method('storage.' + name + '.set'),
      remove: method('storage.' + name + '.remove'), clear: method('storage.' + name + '.clear'),
      getBytesInUse: method('storage.' + name + '.getBytesInUse'),
      setAccessLevel: method('storage.' + name + '.setAccessLevel'),
      onChanged: event('storage.' + name + '.onChanged'),
      QUOTA_BYTES: 10485760,
    });
    const locale = String(config.locale ?? 'en');
    const isRight = /^(ar|fa|he|iw|ur|yi)(_|$)/.test(locale);
    const known = {
      '@@extension_id': config.id, '@@ui_locale': locale, '@@bidi_dir': isRight ? 'rtl' : 'ltr', '@@bidi_reversed_dir': isRight ? 'ltr' : 'rtl',
      '@@bidi_start_edge': isRight ? 'right' : 'left', '@@bidi_end_edge': isRight ? 'left' : 'right',
    };
    // The names count without their case. Some extensions have thousands.
    let texts;
    const message = (key, values) => {
      if (texts === undefined) texts = new Map(Object.entries(config.messages ?? {}).map(([name, entry]) => [name.toLowerCase(), entry]));
      const entry = texts.get(String(key).toLowerCase());
      if (entry === undefined) return Object.hasOwn(known, key) ? known[key] : '';
      const list = (Array.isArray(values) ? values : values === undefined || values === null ? [] : [values]).map(String);
      if (list.length > 9) return undefined;
      const holders = new Map(Object.entries(entry.placeholders ?? {}).map(([name, holder]) => [name.toLowerCase(), String(holder?.content ?? '')]));
      // What was put in is not looked at again: it may be what somebody has typed.
      const numbers = (part) => part.replace(/\$(\$+|\d)/g, (_, what) => (what[0] === '$' ? what : list[what - 1] ?? ''));
      return String(entry.message ?? '').replace(/\$([\w@]+)\$|\$(\$+|\d)/g, (all, name, other) => {
        if (name === undefined) return numbers('$' + other);
        const holder = holders.get(name.toLowerCase());
        return holder === undefined ? all : numbers(holder);
      });
    };
    const runtime = {
      id: config.id,
      getURL: (path) => config.base + String(path).replace(/^\//, ''),
      getManifest: () => JSON.parse(JSON.stringify(config.manifest)),
      sendMessage(...args) {
        const back = typeof args.at(-1) === 'function' ? args.pop() : undefined;
        // The name of an extension may come first. There is only its own.
        if (args.length > 1 && typeof args[0] === 'string') {
          if (args[0] !== config.id) return call('runtime.nobody', [], back);
          args.shift();
        }
        return call('runtime.sendMessage', [args[0] ?? null], back);
      },
      connect(to, info) {
        const { name = '' } = (typeof to === 'object' && to !== null ? to : info) ?? {};
        const id = config.key + ':' + ++last;
        send({ do: 'connect', port: id, name: String(name) });
        return makePort(id, String(name));
      },
      onMessage: event('runtime.onMessage'),
      onConnect: event('runtime.onConnect'),
      get lastError() { return lastError; },
    };
    const chrome = {
      runtime,
      storage: { local: area('local'), sync: area('sync'), session: area('session'), managed: area('managed'), AccessLevel: { TRUSTED_CONTEXTS: 'TRUSTED_CONTEXTS', TRUSTED_AND_UNTRUSTED_CONTEXTS: 'TRUSTED_AND_UNTRUSTED_CONTEXTS' }, onChanged: event('storage.onChanged') },
      i18n: { getMessage: message, getUILanguage: () => locale.replace(/_/g, '-'), getAcceptLanguages: (back) => { const all = [locale.replace(/_/g, '-')]; if (typeof back === 'function') back(all); return Promise.resolve(all); } },
      extension: { getURL: runtime.getURL, inIncognitoContext: config.private === true },
    };
    const logins = new Map();
    if (config.own === true) {
      const rights = new Set([...config.manifest.permissions ?? [], ...config.granted ?? []]);
      assignOwn(chrome, runtime, { method, event, rights, config, send, makePort, call, logins });
    }
    // The first who knows a name and a password counts, or who says that there is none.
    const login = (n, details) => {
      const asked = [...logins.values()].map(async (f) => {
        const { authCredentials: a, cancel } = (await f(details)) ?? {};
        if (cancel === true) return { cancel };
        if (a === undefined || a === null) throw undefined;
        return { authCredentials: { username: String(a.username), password: String(a.password) } };
      });
      // The prelude's Promise has no any(). Only the first answer counts,
      // and the browser must also hear when nobody has one.
      let left = asked.length;
      if (!left) send({ do: 'login', n });
      for (const one of asked) one.then((value) => {
        if (!left) return;
        left = 0;
        send({ do: 'login', n, value });
      }, (e) => {
        if (left && --left === 0) send({ do: 'login', n });
        if (e !== undefined) log(String(e?.stack ?? e));
      });
    };
    // An answer to a message may come later: from a promise, or through the
    // function that the listener has got.
    const answer = (n, args) => {
      let open = true;
      const reply = (value) => {
        if (!open) return;
        open = false;
        try { send({ do: 'answer', n, value: value ?? null }); } catch (e) { send({ do: 'answer', n, error: String(e?.message ?? e) }); }
      };
      const results = fire(events.get('runtime.onMessage'), [...args, reply]);
      const later = results.find((r) => typeof r?.then === 'function');
      if (later !== undefined) {
        later.then(reply, (e) => {
          if (!open) return;
          open = false;
          send({ do: 'answer', n, error: String(e?.message ?? e) });
        });
      } else if (open && !results.includes(true)) {
        open = false;
        send({ do: 'none', n });
      }
    };
    const hear = (m) => {
      if (m.do === 'part') {
        // The beginning of a long text; the rest is the result.
        const w = waiting.get(m.n);
        if (w) (w.parts ??= []).push(m.value);
        return;
      }
      if (m.do === 'result') {
        const w = waiting.get(m.n);
        waiting.delete(m.n);
        if (m.error !== undefined) w?.failed(new Error(m.error));
        else if (w?.parts) w.done(w.parts.concat(m.value).join(''));
        else w?.done(m.value ?? undefined);
      } else if (m.do === 'event') {
        if (m.name === 'runtime.onMessage') answer(m.n, m.args);
        else fire(events.get(m.name), m.args);
      } else if (m.do === 'connect') {
        const port = makePort(m.port, m.name, m.sender);
        fire(events.get('runtime.onConnect'), [port]);
      } else if (m.do === 'post') {
        const p = ports.get(m.port);
        if (p !== undefined) fire(p.own.said, [m.value, p.port]);
      } else if (m.do === 'close') {
        ports.get(m.port)?.end();
      } else if (m.do === 'login') {
        login(m.n, m.value);
      }
    };
    return { chrome, hear };
  };

  // What only the pages of the extension itself have.
  const assignOwn = function (chrome, runtime, { method, event, rights, send, makePort, config, logins }) {
    const none = () => event('none');
    // What is answered here: to the function that is the last argument, or with a promise.
    const known = (value) => (...args) => {
      const back = args.at(-1);
      if (typeof back !== 'function') return Promise.resolve(value);
      Promise.resolve().then(() => back(value));
      return undefined;
    };
    const quiet = known(undefined);
    let ports = 0;
    Object.assign(runtime, {
      onInstalled: event('runtime.onInstalled'), onStartup: event('runtime.onStartup'),
      onSuspend: none(), onUpdateAvailable: none(), onMessageExternal: none(), onConnectExternal: none(),
      openOptionsPage: method('runtime.openOptionsPage'),
      setUninstallURL: quiet,
      getPlatformInfo: (back) => known({ os: 'mac', arch: 'arm64', nacl_arch: 'arm' })(back),
      getContexts: method('runtime.getContexts'),
      ContextType: { TAB: 'TAB', POPUP: 'POPUP', BACKGROUND: 'BACKGROUND', OFFSCREEN_DOCUMENT: 'OFFSCREEN_DOCUMENT', SIDE_PANEL: 'SIDE_PANEL' },
      reload: method('runtime.reload'),
      OnInstalledReason: { INSTALL: 'install', UPDATE: 'update', CHROME_UPDATE: 'chrome_update' },
    });
    chrome.tabs = {
      query: method('tabs.query'), get: method('tabs.get'), create: method('tabs.create'), update: method('tabs.update'),
      remove: method('tabs.remove'), reload: method('tabs.reload'), getCurrent: method('tabs.getCurrent'),
      captureVisibleTab: method('tabs.captureVisibleTab'), MAX_CAPTURE_VISIBLE_TAB_CALLS_PER_SECOND: 2,
      sendMessage(tab, message, ...rest) {
        const back = rest.find((r) => typeof r === 'function');
        const options = rest.find((r) => typeof r === 'object' && r !== null) ?? {};
        return method('tabs.sendMessage')(tab, message ?? null, options, back);
      },
      connect(tab, info) {
        const id = config.key + ':t' + ++ports;
        send({ do: 'connect', port: id, name: String(info?.name ?? ''), tab, frame: info?.frameId });
        return makePort(id, String(info?.name ?? ''));
      },
      onUpdated: event('tabs.onUpdated'), onActivated: event('tabs.onActivated'), onRemoved: event('tabs.onRemoved'),
      onCreated: event('tabs.onCreated'), onReplaced: none(), onMoved: none(), onAttached: none(), onDetached: none(),
      TAB_ID_NONE: -1,
    };
    chrome.windows = {
      WINDOW_ID_NONE: -1, WINDOW_ID_CURRENT: -2,
      onFocusChanged: event('windows.onFocusChanged'), onRemoved: event('windows.onRemoved'), onCreated: event('windows.onCreated'), onBoundsChanged: none(),
    };
    for (const name of ['get', 'getCurrent', 'getLastFocused', 'getAll', 'create', 'update', 'remove']) chrome.windows[name] = method('windows.' + name);
    chrome.commands = { getAll: method('commands.getAll'), onCommand: event('commands.onCommand') };
    chrome.management = {
      getSelf: (back) => {
        const { name, version, description = '', permissions = [], host_permissions: hosts = [] } = runtime.getManifest();
        const self = { id: config.id, name, version, description, enabled: true, installType: 'normal', type: 'extension', mayDisable: true, permissions, hostPermissions: hosts };
        if (typeof back === 'function') back(self);
        return Promise.resolve(self);
      },
    };
    // Each page sees itself: another one may be in another process.
    chrome.extension.getViews = ({ type } = {}) => (config.back === true || (type !== undefined && type !== 'tab') ? [] : [window]);
    chrome.extension.getBackgroundPage = () => (config.back === true ? window : null);
    chrome.action = {
      setBadgeText: method('action.setBadgeText'), setTitle: method('action.setTitle'), setPopup: method('action.setPopup'),
      // Only a file of the extension: what it has drawn itself stays unseen.
      setIcon: (info, back) => (info?.path === undefined ? quiet(back) : method('action.setIcon')({ path: info.path }, back)),
      setBadgeBackgroundColor: quiet, setBadgeTextColor: quiet, enable: quiet, disable: quiet,
      getBadgeText: method('action.getBadgeText'), getTitle: method('action.getTitle'), getPopup: method('action.getPopup'), isEnabled: known(true), openPopup: method('action.openPopup'),
      onClicked: event('action.onClicked'),
    };
    chrome.permissions = {
      contains: method('permissions.contains'), getAll: method('permissions.getAll'),
      request: method('permissions.request'), remove: method('permissions.remove'),
      onAdded: event('permissions.onAdded'), onRemoved: event('permissions.onRemoved'),
    };
    // With the first call it gets what it has a right to, and more when the user gives it more.
    // What it loses stays, but the browser does nothing for it any more.
    const has = (name) => rights.has(name) && chrome[name] === undefined;
    const fill = () => {
    if (has('webNavigation')) {
      chrome.webNavigation = { getFrame: method('webNavigation.getFrame'), getAllFrames: method('webNavigation.getAllFrames') };
      for (const name of ['onBeforeNavigate', 'onCommitted', 'onDOMContentLoaded', 'onCompleted']) chrome.webNavigation[name] = event('webNavigation.' + name);
      for (const name of ['onErrorOccurred', 'onCreatedNavigationTarget', 'onHistoryStateUpdated', 'onReferenceFragmentUpdated', 'onTabReplaced']) chrome.webNavigation[name] = none();
    }
    if (has('scripting')) {
      const script = method('scripting.executeScript');
      chrome.scripting = {
        ExecutionWorld: { ISOLATED: 'ISOLATED', MAIN: 'MAIN' },
        executeScript({ func, args = [], ...rest }, back) {
          const code = typeof func === 'function' ? '(' + Function.prototype.toString.call(func) + ')(...' + JSON.stringify(args) + ')' : undefined;
          return script({ ...rest, code }, back);
        },
        insertCSS: method('scripting.insertCSS'), removeCSS: method('scripting.removeCSS'),
        registerContentScripts: method('scripting.registerContentScripts'), updateContentScripts: method('scripting.updateContentScripts'),
        getRegisteredContentScripts: method('scripting.getRegisteredContentScripts'), unregisterContentScripts: method('scripting.unregisterContentScripts'),
      };
    }
    // The browser tells of all requests that the extension may see; what a listener wants of them
    // is chosen here.
    if (has('webRequest')) {
      const pattern = (p) => {
        if (p === '<all_urls>') return /^(https?|wss?):/;
        const [, scheme, host, path] = /^(\*|[a-z]+):\/\/([^/]*)(\/.*)$/.exec(p) ?? [];
        if (path === undefined) throw new Error(p + ' is no pattern for addresses');
        const plain = (t) => t.replace(/[.+?^${}()|[\]\\]/g, '\\$&');
        const place = host === '*' ? '[^/]+' : host.startsWith('*.') ? '([^/]+\\.)?' + plain(host.slice(2)) : plain(host);
        return new RegExp('^' + (scheme === '*' ? '(https?|wss?)' : scheme) + '://' + place + (host.includes(':') ? '' : '(:\\d+)?') + plain(path).replace(/\*/g, '.*') + '$');
      };
      const chosen = ({ urls = ['<all_urls>'], types, tabId } = {}) => {
        const patterns = urls.map(pattern);
        return (d) => (types === undefined || types.includes(d.type)) && (tabId === undefined || tabId === -1 || tabId === d.tabId) && patterns.some((p) => p.test(d.url));
      };
      const requests = (name) => {
        const all = event('webRequest.' + name);
        const own = new Map();
        return {
          addListener(f, filter, extra = []) {
            if (extra.includes('blocking')) throw new Error('You do not have permission to use blocking webRequest listeners.');
            const fits = chosen(filter);
            const heard = (d) => { if (fits(d)) f(d); };
            all.removeListener(own.get(f));
            own.set(f, heard);
            all.addListener(heard);
          },
          removeListener(f) { all.removeListener(own.get(f)); own.delete(f); },
          hasListener: (f) => own.has(f), hasListeners: () => own.size > 0,
        };
      };
      chrome.webRequest = { MAX_HANDLER_BEHAVIOR_CHANGED_CALLS_PER_10_MINUTES: 20, handlerBehaviorChanged: quiet };
      for (const name of ['onBeforeRequest', 'onBeforeRedirect', 'onResponseStarted', 'onCompleted', 'onErrorOccurred']) chrome.webRequest[name] = requests(name);
      for (const name of ['onBeforeSendHeaders', 'onSendHeaders', 'onHeadersReceived']) chrome.webRequest[name] = none();
      // A server wants a name and a password. The browser waits for all who listen, but not for ever.
      const all = event('webRequest.onAuthRequired');
      chrome.webRequest.onAuthRequired = {
        addListener(f, filter, extra = []) {
          const later = extra.includes('asyncBlocking');
          const says = later || extra.includes('blocking');
          if (says && !has('webRequestAuthProvider')) throw new Error('You do not have permission to use blocking webRequest listeners. The permission webRequestAuthProvider is needed.');
          const fits = chosen(filter);
          all.addListener(f);
          logins.set(f, (d) => {
            if (!fits(d)) return undefined;
            if (later) return new Promise((done) => { f(d, done); });
            const said = f(d);
            return says ? said : undefined;
          });
        },
        removeListener(f) { all.removeListener(f); logins.delete(f); },
        hasListener: (f) => logins.has(f), hasListeners: () => logins.size > 0,
      };
    }
    if (has('declarativeNetRequest')) {
      chrome.declarativeNetRequest = {
        DYNAMIC_RULESET_ID: '_dynamic', SESSION_RULESET_ID: '_session', MAX_NUMBER_OF_DYNAMIC_RULES: 5000, MAX_NUMBER_OF_SESSION_RULES: 5000,
        RuleActionType: { BLOCK: 'block', ALLOW: 'allow', ALLOW_ALL_REQUESTS: 'allowAllRequests', REDIRECT: 'redirect', MODIFY_HEADERS: 'modifyHeaders', UPGRADE_SCHEME: 'upgradeScheme' },
        setExtensionActionOptions: quiet,
      };
      for (const name of ['getEnabledRulesets', 'updateEnabledRulesets', 'getDynamicRules', 'getSessionRules', 'updateDynamicRules', 'updateSessionRules', 'isRegexSupported']) {
        chrome.declarativeNetRequest[name] = method('declarativeNetRequest.' + name);
      }
    }
    if (has('idle')) {
      chrome.idle = {
        queryState: method('idle.queryState'), setDetectionInterval: method('idle.setDetectionInterval'), onStateChanged: event('idle.onStateChanged'),
        IdleState: { ACTIVE: 'active', IDLE: 'idle', LOCKED: 'locked' },
      };
    }
    if (has('notifications')) {
      chrome.notifications = {
        onClicked: event('notifications.onClicked'), onClosed: event('notifications.onClosed'), onButtonClicked: event('notifications.onButtonClicked'),
        onPermissionLevelChanged: none(),
      };
      for (const name of ['create', 'update', 'clear', 'getAll', 'getPermissionLevel']) chrome.notifications[name] = method('notifications.' + name);
    }
    if (has('offscreen')) {
      const reasons = ['TESTING', 'AUDIO_PLAYBACK', 'IFRAME_SCRIPTING', 'DOM_SCRAPING', 'BLOBS', 'DOM_PARSER', 'USER_MEDIA', 'DISPLAY_MEDIA', 'WEB_RTC',
        'CLIPBOARD', 'LOCAL_STORAGE', 'WORKERS', 'BATTERY_STATUS', 'MATCH_MEDIA', 'GEOLOCATION'];
      chrome.offscreen = {
        Reason: Object.fromEntries(reasons.map((r) => [r, r])),
        createDocument: method('offscreen.createDocument'), closeDocument: method('offscreen.closeDocument'), hasDocument: method('offscreen.hasDocument'),
      };
    }
    if (has('sidePanel')) {
      chrome.sidePanel = {
        open: method('sidePanel.open'), setOptions: method('sidePanel.setOptions'), getOptions: method('sidePanel.getOptions'),
        setPanelBehavior: method('sidePanel.setPanelBehavior'), getPanelBehavior: method('sidePanel.getPanelBehavior'),
      };
    }
    if (has('alarms')) {
      chrome.alarms = {
        create(name, info) { return typeof name === 'string' ? method('alarms.create')(name, info) : method('alarms.create')('', name); },
        get: (name, back) => method('alarms.get')(name ?? '', back), getAll: method('alarms.getAll'),
        clear: (name, back) => method('alarms.clear')(name ?? '', back), clearAll: method('alarms.clearAll'),
        onAlarm: event('alarms.onAlarm'),
      };
    }
    if (has('contextMenus')) {
      let made = 0;
      chrome.contextMenus = {
        create(item, back) {
          const { id = 'item-' + ++made, onclick: _, ...rest } = item;
          method('contextMenus.create')({ ...rest, id }, back ?? (() => {}));
          return id;
        },
        update: method('contextMenus.update'), remove: method('contextMenus.remove'), removeAll: method('contextMenus.removeAll'),
        onClicked: event('contextMenus.onClicked'),
        ContextType: { ALL: 'all', PAGE: 'page', SELECTION: 'selection', LINK: 'link', EDITABLE: 'editable', IMAGE: 'image' },
      };
    }
    };
    fill();
    if (config.manifest.optional_permissions?.length > 0) {
      chrome.permissions.onAdded.addListener(({ permissions = [] }) => {
        for (const name of permissions) rights.add(name);
        fill();
      });
    }
  };

  const say = (line) => { tellHost('world', line); };
  const log = (line) => { native.log(4, line); };

  // ----- a page of the extension itself -----

  if (what === 'own') {
    const config = JSON.parse(text);
    // From then on it can hear of what has woken it.
    window.addEventListener('load', () => { say(JSON.stringify({ do: 'ready', x: config.id })); });
    // `makeApi` finds it by its name.
    const { chrome, hear } = makeApi(say, log, config);
    // A page below a button is as large as what is in it. It says so each time that this changes.
    let said = '';
    const measure = () => {
      const root = document.documentElement;
      if (root === null) return;
      const { style } = root;
      const had = root.hasAttribute('style');
      const [width, priority] = [style.getPropertyValue('width'), style.getPropertyPriority('width')];
      style.setProperty('width', 'max-content', 'important');
      const w = Math.min(Math.max(Math.ceil(root.getBoundingClientRect().width), 25), 800);
      style.setProperty('width', w + 'px', 'important');
      const h = Math.min(Math.max(Math.ceil(root.getBoundingClientRect().height), 25), 600);
      if (width === '') style.removeProperty('width');
      else style.setProperty('width', width, priority);
      if (!had) root.removeAttribute('style');
      const line = JSON.stringify({ do: 'size', x: config.id, w, h });
      if (line !== said) say(said = line);
    };
    let watch;
    const beginMeasuring = () => {
      if (watch !== undefined) return;
      watch = new ResizeObserver(measure);
      for (const part of [document.documentElement, document.body]) if (part !== null) watch.observe(part);
      measure();
    };
    internals.worlds = { __proto__: null, hear: (m) => { if (m.x !== config.id) return; if (m.do === 'measure') beginMeasuring(); else hear(m); } };
    for (const name of ['chrome', 'browser']) {
      Object.defineProperty(window, name, { __proto__: null, value: chrome, writable: true, configurable: true, enumerable: true });
    }
    Object.defineProperty(window, 'close', { __proto__: null, value() { chrome.tabs.remove(-1); }, writable: true, configurable: true });
    if (config.back === true) {
      // It is written for a worker, which has no document to load scripts with.
      window.importScripts = (...files) => {
        for (const file of files) {
          const ask = new XMLHttpRequest();
          ask.open('GET', file, false);
          ask.send();
          if (ask.status !== 200) throw new DOMException('the script was not found: ' + file, 'NetworkError');
          (0, window.eval)(ask.responseText + '\n//# sourceURL=' + file);
        }
      };
      window.skipWaiting = async () => {};
      window.clients = { claim: async () => {}, matchAll: async () => [], openWindow: async (url) => { await chrome.tabs.create({ url }); return null; } };
      window.registration = { scope: config.base, showNotification: async () => {} };
    }
    return undefined;
  }

  // ----- the world, seen from inside -----

  // Everything here is of the world but `page`, whose functions take what `out` has
  // made and give what `into` has to see.
  const inside = function (page, text) {
    const G = globalThis;
    const config = JSON.parse(text);
    // From a proxy to what is behind it, and back.
    const behind = new WeakMap();
    const fronts = new WeakMap();
    // What script has put on a node.
    const extras = new WeakMap();
    // Prototypes that classes of the world have given to objects of the page.
    const heirs = new WeakMap();
    // Functions and listeners of the world, and what stands for them in the page.
    const stands = new WeakMap();
    const pageWindow = page.window;
    behind.set(G, pageWindow);
    fronts.set(pageWindow, G);
    const plainOf = new Map([[page.objectPrototype, Object.prototype], [page.functionPrototype, Function.prototype], [page.arrayPrototype, Array.prototype], [page.errorPrototype, Error.prototype]]);
    const isObject = (v) => (typeof v === 'object' && v !== null) || typeof v === 'function';
    const { getPrototypeOf, defineProperty, getOwnPropertyDescriptor } = Object;
    const typeName = getOwnPropertyDescriptor(getPrototypeOf(Uint8Array.prototype), Symbol.toStringTag).get;
    const bufferLength = getOwnPropertyDescriptor(ArrayBuffer.prototype, 'byteLength').get;
    const isBuffer = (v) => { try { bufferLength.call(v); return true; } catch { return false; } };

    // ----- to the page -----

    const standFor = (f, self) => {
      let stand = stands.get(f);
      if (stand === undefined) {
        stand = page.stand((receiver, args) => {
          try {
            const list = [];
            for (let i = 0; i < args.length; i++) list.push(into(args[i]));
            return out(Reflect.apply(f, self ?? into(receiver), list));
          } catch (e) {
            page.log(describe(e));
            return undefined;
          }
        });
        stands.set(f, stand);
        fronts.set(stand, f);
      }
      return stand;
    };
    const describe = (e) => { try { return String(e?.stack ?? e); } catch { return 'an error'; } };
    const out = (v, depth = 0) => {
      if (!isObject(v)) return v;
      const known = behind.get(v);
      if (known !== undefined) return known;
      if (typeof v === 'function') return standFor(v);
      if (depth > 30) throw new TypeError('the object is too deep for the page');
      if (Array.isArray(v)) {
        const list = page.list();
        for (let i = 0; i < v.length; i++) page.put(list, i, out(v[i], depth + 1));
        return list;
      }
      if (ArrayBuffer.isView(v)) return page.view(typeName.call(v) ?? 'DataView', v.buffer, v.byteOffset, v.byteLength);
      if (isBuffer(v)) return page.view('ArrayBuffer', v, 0, v.byteLength);
      if (v instanceof Promise) return page.promise((done, failed) => { v.then((x) => done(out(x)), (e) => failed(out(e))); });
      if (v instanceof Error) return page.error(String(v.name), String(v.message));
      if (v instanceof Date) return page.date(v.getTime());
      if (v instanceof RegExp) return page.pattern(v.source, v.flags);
      // One that is a listener has to be the same each time.
      const listens = typeof v.handleEvent === 'function' ? 'handleEvent' : typeof v.acceptNode === 'function' ? 'acceptNode' : undefined;
      if (listens !== undefined) {
        const stand = stands.get(v) ?? page.record();
        if (!stands.has(v)) {
          page.put(stand, listens, page.stand((_, args) => {
            try { return out(v[listens](into(args[0]))); } catch (e) { page.log(describe(e)); return undefined; }
          }));
          stands.set(v, stand);
          fronts.set(stand, v);
        }
        return stand;
      }
      const record = page.record();
      for (const key of Object.keys(v)) page.put(record, key, out(v[key], depth + 1));
      return record;
    };

    // ----- from the page -----

    const into = (v) => {
      if (!isObject(v)) return v;
      const known = fronts.get(v);
      if (known !== undefined) return known;
      const plain = plainOf.get(v);
      if (plain !== undefined) return plain;
      if (typeof v !== 'function') {
        const cls = page.classOf(v);
        if (cls === undefined) {
          if (Array.isArray(v)) {
            const list = [];
            for (let i = 0, n = v.length; i < n; i++) list.push(into(page.get(v, i)));
            return list;
          }
          if (page.isPromise(v)) return new Promise((done, failed) => { page.settled(v, (x) => done(into(x)), (e) => failed(into(e))); });
          if (ArrayBuffer.isView(v)) {
            const name = typeName.call(v);
            return name === undefined ? new DataView(new Uint8Array(v.buffer).slice().buffer) : new G[name](v);
          }
          if (isBuffer(v)) return new Uint8Array(v).slice().buffer;
          const error = page.asError(v);
          if (error !== undefined) {
            const made = new (typeof G[error[0]] === 'function' && error[0].endsWith('Error') ? G[error[0]] : Error)(error[1]);
            return made;
          }
        }
      }
      // An object of its own that can be called if this can, without a `prototype`
      // that could not be hidden.
      const target = typeof v === 'function' ? (function () {}).bind() : {};
      const front = new Proxy(target, new Behind(v));
      behind.set(front, v);
      fronts.set(v, front);
      return front;
    };
    const guarded = (f) => { try { return f(); } catch (e) { throw into(e); } };

    // What arrays do, for lists of the page, of which only items are asked.
    const walks = new Set([Symbol.iterator, 'forEach', 'keys', 'values', 'entries']);

    class Behind {
      constructor(v) { this.v = v; }

      // Of the interface, as it was at the start; undefined if there is none.
      find(key) { return page.find(this.v, key); }

      isNode() { return page.isNode(this.v); }

      get(_, key, receiver) {
        const { v } = this;
        const own = extras.get(v);
        if (own !== undefined && Object.hasOwn(own, key)) return Reflect.get(own, key, receiver);
        const heir = heirs.get(v);
        if (heir !== undefined) return Reflect.get(heir, key, receiver);
        const found = this.find(key);
        if (found !== undefined) {
          if (found.get !== undefined) return guarded(() => into(page.apply(found.get, out(receiver), [])));
          if (walks.has(key) && page.isList(v)) return Array.prototype[key];
          // What native code answers for looks like a value.
          if (typeof found.value !== 'function' && !page.isKnown(v)) return guarded(() => into(page.get(v, key)));
          return into(found.value);
        }
        if (typeof v === 'function') return Reflect.get(Function.prototype, key, receiver);
        // These two are properties of the node itself, and not of its interface.
        const isWindow = key === 'defaultView' || key === 'contentWindow';
        if ((isWindow || !this.isNode()) && guarded(() => page.has(v, key))) return guarded(() => into(page.get(v, key)));
        return Reflect.get(page.isException(v) ? Error.prototype : Object.prototype, key, receiver);
      }

      set(_, key, value, receiver) {
        const { v } = this;
        const found = this.find(key);
        if (found?.set !== undefined) guarded(() => page.apply(found.set, out(receiver), [out(value)]));
        else if (found !== undefined && 'get' in found) return true;
        else if (typeof v === 'function' || this.isNode() || heirs.has(v)) this.extra()[key] = value;
        else guarded(() => page.set(v, key, out(value)));
        return true;
      }

      extra() {
        let own = extras.get(this.v);
        if (own === undefined) extras.set(this.v, (own = { __proto__: null }));
        return own;
      }

      has(_, key) {
        const own = extras.get(this.v);
        return (own !== undefined && key in own) || this.find(key) !== undefined
          || (typeof this.v !== 'function' && !this.isNode() && guarded(() => page.has(this.v, key))) || key in Object.prototype;
      }

      deleteProperty(_, key) {
        const own = extras.get(this.v);
        if (own !== undefined && key in own) return delete own[key];
        return typeof this.v === 'function' || this.isNode() || guarded(() => page.remove(this.v, key));
      }

      ownKeys() {
        const keys = Reflect.ownKeys(extras.get(this.v) ?? {});
        if (typeof this.v !== 'function' && !this.isNode()) {
          const more = guarded(() => page.keys(this.v));
          for (let i = 0; i < more.length; i++) if (!keys.includes(more[i])) keys.push(more[i]);
        }
        return keys;
      }

      getOwnPropertyDescriptor(_, key) {
        const own = extras.get(this.v);
        if (own !== undefined && key in own) return { ...getOwnPropertyDescriptor(own, key), configurable: true };
        const there = page.ownOf(this.v, key);
        if (there === undefined) return undefined;
        const { get, set } = there;
        if (get !== undefined || set !== undefined) return { get: into(get), set: into(set), enumerable: there.enumerable, configurable: true };
        return { value: into(there.value), writable: true, enumerable: there.enumerable, configurable: true };
      }

      defineProperty(_, key, d) {
        defineProperty(this.extra(), key, { ...d, configurable: true });
        return d.configurable !== false;
      }

      getPrototypeOf() { return heirs.get(this.v) ?? into(page.protoOf(this.v)); }

      setPrototypeOf(_, proto) {
        heirs.set(this.v, proto);
        return true;
      }

      preventExtensions() { return false; }

      apply(_, self, args) {
        return guarded(() => into(page.apply(this.v, out(self), args.map((a) => out(a)))));
      }

      construct(_, args, target) {
        const made = guarded(() => page.construct(this.v, args.map((a) => out(a))));
        const front = into(made);
        // A class of the world that extends one of the page.
        if (target !== fronts.get(this.v) && isObject(target?.prototype)) heirs.set(made, target.prototype);
        return front;
      }
    }

    // ----- the global object -----

    const names = page.names();
    for (let i = 0; i < names.length; i++) {
      const name = names[i];
      if (name in G && name !== 'console') continue;
      defineProperty(G, name, {
        get: () => guarded(() => into(page.ofWindow(name))),
        set(value) {
          if (!page.setOfWindow(name, () => out(value))) defineProperty(G, name, { value, writable: true, configurable: true, enumerable: true });
        },
        configurable: true, enumerable: false,
      });
    }
    const own = (name, value) => defineProperty(G, name, { value, writable: true, configurable: true, enumerable: true });
    own('window', G);
    own('self', G);
    own('customElements', null);
    for (const name of ['setTimeout', 'setInterval']) {
      const real = into(page.ofWindow(name));
      // Text would run as a script of the page.
      own(name, (f, ...rest) => {
        if (typeof f !== 'function') throw new TypeError(name + ' takes a function here');
        return real(f, ...rest);
      });
    }

    const { chrome, hear } = makeApi((line) => page.say(line), (line) => page.log(line), config);
    own('chrome', chrome);
    own('browser', chrome);

    // The sheets that are there, by their text.
    const sheets = new Map();
    const style = (css) => {
      const sheet = new G.CSSStyleSheet();
      sheet.replaceSync(css);
      sheets.set(css, sheet);
      G.document.adoptedStyleSheets = [...G.document.adoptedStyleSheets, sheet];
    };
    const unstyle = (css) => {
      const sheet = sheets.get(css);
      if (sheet === undefined || !sheets.delete(css)) return;
      G.document.adoptedStyleSheets = [...G.document.adoptedStyleSheets].filter((s) => s !== sheet);
    };
    // With `main` they are scripts of the page: they see its variables, and nothing of here.
    const runAll = (list, main) => {
      let result;
      for (const { name, code } of list) {
        const source = code + '\n//# sourceURL=' + config.base + name;
        try {
          result = main === true ? guarded(() => into(page.runThere(source))) : page.run(source, hear);
        } catch (e) {
          page.log(describe(e));
          throw e;
        }
      }
      return result;
    };
    const whenRoot = (f) => {
      if (G.document.documentElement !== null) return f();
      const watch = new G.MutationObserver(() => {
        if (G.document.documentElement === null) return;
        watch.disconnect();
        f();
      });
      watch.observe(G.document, { childList: true });
      return undefined;
    };
    const whenRead = (f) => {
      if (G.document.readyState !== 'loading') return f();
      G.document.addEventListener('DOMContentLoaded', f, { once: true });
      return undefined;
    };
    const attempt = (f) => { try { f(); } catch { /* It was written down. */ } };
    whenRoot(() => { for (const css of config.css ?? []) attempt(() => style(css)); });
    for (const { when, files, main } of config.scripts ?? []) {
      (when === 'document_start' ? whenRoot : whenRead)(() => attempt(() => runAll(files, main)));
    }
    return (line) => {
      const m = JSON.parse(line);
      if (m.do !== 'inject') return hear(m);
      const answer = (more) => page.say(JSON.stringify({ do: 'answer', n: m.n, x: config.id, ...more }));
      try {
        for (const css of m.css ?? []) (m.off === true ? unstyle : style)(css);
        const result = runAll(m.files ?? [], m.main);
        if (typeof result?.then === 'function') result.then((value) => answer({ value: value ?? null }), (e) => answer({ error: String(e?.message ?? e) }));
        else answer({ value: result ?? null });
      } catch (e) {
        answer({ error: String(e?.message ?? e) });
      }
      return undefined;
    };
  };

  // ----- the page, seen from the world -----

  const makePage = () => {
    const { getPrototypeOf, getOwnPropertyDescriptor, defineProperty } = Object;
    const { apply, construct, ownKeys, has, deleteProperty } = Reflect;
    const objectPrototype = getPrototypeOf({});
    const functionPrototype = getPrototypeOf(apply);
    const arrayPrototype = getPrototypeOf([]);
    const { Error: PageError, Date: PageDate, RegExp: PagePattern, ArrayBuffer: PageBuffer, DOMException: Exception } = window;
    const { toString: toText } = objectPrototype;
    const { value: errorPrototype } = getOwnPropertyDescriptor(PageError, 'prototype');
    const { set: fill } = getPrototypeOf(window.Uint8Array.prototype);
    const Bytes = window.Uint8Array;
    // Prototypes and constructors of interfaces: what was in them, and the one above.
    const seen = new WeakMap();
    const look = (object) => {
      if (object === null || object === undefined || object === objectPrototype || object === functionPrototype || object === errorPrototype) return undefined;
      const known = seen.get(object);
      if (known !== undefined) return known;
      const own = Object.create(null);
      const keys = ownKeys(object);
      for (let i = 0; i < keys.length; i++) {
        const d = getOwnPropertyDescriptor(object, keys[i]);
        if (d !== undefined) own[keys[i]] = Object.setPrototypeOf(d, null);
      }
      const record = { __proto__: null, own, up: undefined, object, isClass: typeof object === 'function' };
      seen.set(object, record);
      record.up = look(getPrototypeOf(object));
      return record;
    };
    const lookAt = (value) => {
      if (typeof value !== 'function') return value;
      const d = getOwnPropertyDescriptor(value, 'prototype');
      if (d !== undefined && typeof d.value === 'object' && d.value !== null) {
        look(value);
        look(d.value);
      }
      return value;
    };
    // The names of the window. Those of interfaces are only looked up when they are used,
    // but for the ones that nearly every script needs: later the page may have changed them.
    const lazy = Object.create(null);
    const there = Object.create(null);
    const names = [];
    const isLanguage = new Set();
    for (let i = 0; i < languageNames.length; i++) isLanguage.add(languageNames[i]);
    const all = ownKeys(window);
    for (let i = 0; i < all.length; i++) {
      const name = all[i];
      if (typeof name !== 'string' || (isLanguage.has(name) && name !== 'console')) continue;
      names[names.length] = name;
      const c = apply(''.charCodeAt, name, [0]);
      if (makers[name] !== undefined || (c >= 65 && c <= 90)) lazy[name] = true;
      else there[name] = Object.setPrototypeOf(getOwnPropertyDescriptor(window, name), null);
    }
    const get = (name) => lookAt(makers[name] !== undefined ? the(name) : window[name]);
    const common = ['EventTarget', 'Node', 'Element', 'HTMLElement', 'SVGElement', 'Document', 'DocumentFragment', 'ShadowRoot',
      'CharacterData', 'Text', 'Comment', 'NodeList', 'HTMLCollection', 'DOMTokenList', 'NamedNodeMap', 'Attr', 'Window',
      'Event', 'CustomEvent', 'UIEvent', 'MouseEvent', 'KeyboardEvent', 'InputEvent', 'FocusEvent', 'PointerEvent', 'MessageEvent', 'SubmitEvent',
      'MutationObserver', 'MutationRecord', 'CSSStyleDeclaration', 'StyleSheet', 'CSSStyleSheet', 'CSSRule', 'CSSStyleRule', 'MediaQueryList',
      'DOMRect', 'DOMRectReadOnly', 'DOMException', 'Location', 'Navigator', 'Storage', 'Range', 'Selection',
      'HTMLInputElement', 'HTMLFormElement', 'HTMLSelectElement', 'HTMLTextAreaElement', 'HTMLButtonElement', 'HTMLOptionElement',
      'HTMLLabelElement', 'HTMLAnchorElement', 'HTMLImageElement', 'HTMLIFrameElement', 'HTMLStyleElement', 'HTMLLinkElement',
      'HTMLScriptElement', 'HTMLDivElement', 'HTMLSpanElement', 'HTMLBodyElement', 'HTMLHtmlElement'];
    const kept = Object.create(null);
    for (let i = 0; i < common.length; i++) {
      const value = lazy[common[i]] === true ? get(common[i]) : undefined;
      if (typeof value === 'function') kept[common[i]] = value;
    }
    const nodes = look(window.Node.prototype);
    const recordOf = (v) => {
      const own = seen.get(v);
      if (own !== undefined) return own;
      if (typeof v === 'function') return undefined;
      for (let i = 0, p = getPrototypeOf(v); p !== null && i < 40; i++, p = getPrototypeOf(p)) {
        const record = seen.get(p) ?? (platform.has(p) ? look(p) : undefined);
        if (record !== undefined) return record;
      }
      return undefined;
    };
    return {
      __proto__: null, window, objectPrototype, functionPrototype, arrayPrototype, errorPrototype, apply, construct, say, log,
      list: () => [],
      record: () => ({}),
      put(target, key, value) { defineProperty(target, key, { __proto__: null, value, writable: true, enumerable: true, configurable: true }); },
      stand: (call) => function () { return call(this, arguments); },
      promise: (run) => new Promise(run),
      settled: whenSettled,
      isPromise: (v) => v instanceof NativePromise,
      error: (name, message) => {
        const error = new PageError(message);
        defineProperty(error, 'name', { __proto__: null, value: name, writable: true, configurable: true });
        return error;
      },
      // Its name and message if it is one of the language.
      asError(v) {
        if (apply(toText, v, []) !== '[object Error]' || v instanceof Exception) return undefined;
        return [asText(v.name), asText(v.message)];
      },
      date: (time) => new PageDate(time),
      pattern: (source, flags) => new PagePattern(source, flags),
      view(name, buffer, from, length) {
        const copy = new PageBuffer(length);
        apply(fill, new Bytes(copy), [new Bytes(buffer, from, length)]);
        return name === 'ArrayBuffer' ? copy : new window[name](copy);
      },
      names: () => names,
      ofWindow(name) {
        if (kept[name] !== undefined) return kept[name];
        if (lazy[name] === true) return get(name);
        const d = there[name];
        if (d === undefined) return undefined;
        if (d.get !== undefined) return apply(d.get, window, []);
        // Numbers such as the size change.
        return typeof d.value === 'function' || typeof d.value === 'object' ? d.value : window[name];
      },
      setOfWindow(name, value) {
        const set = there[name]?.set;
        if (set === undefined) return false;
        apply(set, window, [value()]);
        return true;
      },
      classOf: (v) => recordOf(v),
      isKnown: (v) => seen.has(v),
      isException: (v) => v instanceof Exception,
      isNode(v) {
        for (let r = recordOf(v); r !== undefined; r = r.up) if (r === nodes) return true;
        return false;
      },
      isList: (v) => typeof v !== 'function' && has(v, 'length') && !isA('Storage', v),
      find(v, key) {
        for (let r = recordOf(v); r !== undefined; r = r.up) {
          const d = r.own[key];
          if (d !== undefined && !(key === 'constructor' && d.value === undefined)) return d;
        }
        return undefined;
      },
      ownOf: (v, key) => {
        const record = seen.get(v);
        if (record !== undefined) return record.own[key];
        return typeof v === 'function' || recordOf(v) !== undefined && v instanceof Node ? undefined : getOwnPropertyDescriptor(v, key);
      },
      protoOf(v) {
        const record = recordOf(v);
        if (record === undefined) return typeof v === 'function' ? functionPrototype : objectPrototype;
        if (record.object !== v) return record.object;
        if (record.up !== undefined) return record.up.object;
        return record.isClass ? functionPrototype : v === Exception.prototype ? errorPrototype : objectPrototype;
      },
      get: (v, key) => v[key],
      set: (v, key, value) => { v[key] = value; },
      has: (v, key) => has(v, key),
      keys: (v) => ownKeys(v),
      remove: (v, key) => deleteProperty(v, key),
      run: (code, inWorld) => native.world(code, inWorld),
      runThere: (code) => native.world(code, true),
    };
  };

  // ----- what the browser calls -----

  const begin = (line) => {
    const { id } = JSON.parse(line);
    const all = internals.worlds;
    if (all.open[id] !== undefined) return;
    all.page ??= makePage();
    const source = apply(functionText, inside, []);
    const parts = '(function () {\n"use strict";\nconst assignOwn = undefined;\nconst makeApi = '
      + apply(functionText, makeApi, []) + ';\nreturn ' + source + ';\n})()';
    const start = native.world(parts);
    all.open[id] = start(all.page, line);
    say(JSON.stringify({ do: 'world', x: id }));
  };
  if (internals.worlds === undefined) {
    const open = Object.create(null);
    internals.worlds = { __proto__: null, open, page: undefined, hear(m, line) { open[m.x]?.(line); } };
  }
  if (what === 'begin') {
    const { worlds } = JSON.parse(text);
    // At once, before the page has run anything.
    internals.worlds.page ??= makePage();
    for (let i = 0; i < worlds.length; i++) {
      try { begin(JSON.stringify(worlds[i])); } catch (e) { log('an extension cannot start here: ' + asText(e)); }
    }
  } else if (what === 'hear') {
    internals.worlds.hear(JSON.parse(text), text);
  }
  return undefined;
})
