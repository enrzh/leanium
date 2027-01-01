  // What goes with the `User-Agent` of Chrome on macOS, for pages that compare the two. It follows
  // from that header alone, as the client hints do (`lean_net/src/agent.rs`, with the same brands),
  // and is the same on every computer: nothing here tells what this one is.
  const chromeAgent = /^Mozilla\/5\.0 \(Macintosh; [^)]*\) AppleWebKit\/537\.36 \(KHTML, like Gecko\) Chrome\/(\d{1,4})\.0\.0\.0 Safari\/537\.36$/;
  const chromeMajor = () => apply(regexpExec, chromeAgent, [userAgent])?.[1];
  const hasAgentData = () => secureContext && chromeMajor() !== undefined;
  const addAgentData = (prototype) => define(prototype, {
    get userAgentData() { checkNavigator(this); the('NavigatorUAData'); return values.userAgentData; },
  });
  section('NavigatorUAData', () => {
    const major = chromeMajor();
    const brandList = (rest) => [
      { brand: 'Chromium', version: major + rest },
      { brand: 'Google Chrome', version: major + rest },
      { brand: 'Not)A;Brand', version: '99' + rest },
    ];
    const brands = brandList('');
    listEach(brands, (one) => { freeze(one); });
    freeze(brands);
    const detail = {
      __proto__: null,
      architecture: () => 'arm',
      bitness: () => '64',
      formFactors: () => ['Desktop'],
      fullVersionList: () => brandList('.0.0.0'),
      model: () => '',
      platformVersion: () => '27.0.0',
      uaFullVersion: () => major + '.0.0.0',
      wow64: () => false,
    };
    const low = () => ({ brands: brandList(''), mobile: false, platform: 'macOS' });
    const check = (self) => { if (!self || self !== values.userAgentData) badReceiver(); };
    class NavigatorUAData {
      constructor(key) { guard(key); }
      get brands() { check(this); return brands; }
      get mobile() { check(this); return false; }
      get platform() { check(this); return 'macOS'; }
      async getHighEntropyValues(hints) {
        check(this);
        need(arguments, 1);
        const found = low();
        listEach(Array.from(hints, String), (name) => { if (detail[name] !== undefined) found[name] = detail[name](); });
        return found;
      }
      toJSON() { check(this); return low(); }
    }
    tag(NavigatorUAData);
    return { NavigatorUAData, userAgentData: new NavigatorUAData(only) };
  });

  const addSecureNavigator = (prototype) => {
    if (internals.getPads) define(prototype, {
      getGamepads() { checkNavigator(this); return internals.getPads(); },
    });
    const capture = (self, constraints, success, failure) => {
      checkNavigator(self);
      if (typeof success !== 'function' || typeof failure !== 'function') throw new InvocationError('Expected callbacks');
      the('MediaDevices');
      whenSettled(apply(internals.getUserMedia, values.mediaDevices, [constraints]), success, failure);
    };
    define(prototype, {
      registerProtocolHandler(scheme, url) {
        checkNavigator(this); need(arguments, 2);
        native.protocol(`${scheme}`, `${url}`, false);
      },
      unregisterProtocolHandler(scheme, url) {
        checkNavigator(this); need(arguments, 2);
        native.protocol(`${scheme}`, `${url}`, true);
      },
      getUserMedia(constraints, success, failure) { capture(this, constraints, success, failure); },
      webkitGetUserMedia(constraints, success, failure) { capture(this, constraints, success, failure); },
      get credentials() { checkNavigator(this); the('CredentialsContainer'); return values.credentialsContainer; },
    });
  };
  section('Credential CredentialsContainer ' + keyInterfaces, () => {
    class Credential {
      constructor(key) { guardHeir(key); }
      get id() { throw new TypeError('Illegal invocation'); }
      get type() { throw new TypeError('Illegal invocation'); }
    }
    const keys = webAuthn(Credential);
    const unsupported = () => new DOMException('No credential provider is available', 'NotSupportedError');
    class CredentialsContainer {
      constructor(key) { guard(key); }
      async get(options = {}) {
        if (options?.signal?.aborted) throw options.signal.reason;
        if (options?.publicKey != null) return keys.request(false, options);
        for (const kind of each(['identity', 'otp', 'federated', 'password', 'digital'])) {
          if (options?.[kind]) throw unsupported();
        }
        return null;
      }
      async create(options = {}) {
        if (options?.signal?.aborted) throw options.signal.reason;
        if (options?.publicKey != null) return keys.request(true, options);
        throw unsupported();
      }
      async store(credential) {
        need(arguments, 1);
        throw unsupported();
      }
      async preventSilentAccess() {}
    }
    tag(Credential);
    tag(CredentialsContainer);
    return { ...keys.interfaces, Credential, CredentialsContainer, credentialsContainer: new CredentialsContainer(only) };
  });

  // No deprecations or interventions are reported yet.
  section('ReportingObserver', () => {
    class ReportingObserver {
      constructor(callback, options = {}) {
        callbackArg(callback);
        if (options?.types != null) Array.from(options.types, String);
      }
      observe() {}
      disconnect() {}
      takeRecords() { return []; }
    }
    tag(ReportingObserver);
    return { ReportingObserver };
  });
