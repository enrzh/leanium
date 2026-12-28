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
  // No credential providers are enabled. Never collect, persist or return a secret.
  section('Credential CredentialsContainer', () => {
    class Credential {
      constructor(key) { guard(key); }
      get id() { throw new TypeError('Illegal invocation'); }
      get type() { throw new TypeError('Illegal invocation'); }
    }
    const unsupported = () => new DOMException('No credential provider is available', 'NotSupportedError');
    class CredentialsContainer {
      constructor(key) { guard(key); }
      async get(options = {}) {
        if (options?.signal?.aborted) throw options.signal.reason;
        for (const kind of each(['publicKey', 'identity', 'otp', 'federated', 'password', 'digital'])) {
          if (options?.[kind]) throw unsupported();
        }
        return null;
      }
      async create(options = {}) {
        if (options?.signal?.aborted) throw options.signal.reason;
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
    return { Credential, CredentialsContainer, credentialsContainer: new CredentialsContainer(only) };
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
