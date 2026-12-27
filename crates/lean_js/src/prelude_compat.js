  // No credential providers are enabled. Never collect, persist or return a secret.
  const addCredentials = (prototype) => define(prototype, {
    get credentials() { the('CredentialsContainer'); return values.credentialsContainer; },
  });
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
