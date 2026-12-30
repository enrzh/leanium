  // Only public ceremony inputs and outputs cross the permission channel.
  const keyInterfaces = 'PublicKeyCredential AuthenticatorResponse AuthenticatorAttestationResponse AuthenticatorAssertionResponse';
  const webAuthn = (Credential) => {
    const fail = (name = 'NotAllowedError') => new DOMException('Security key request failed', name);
    const invalid = () => { throw new TypeError('Invalid public key options'); };
    const encode = (value, max = 16384) => {
      const bytes = bufferView(value) ? new CallBytes(value.buffer, value.byteOffset, value.byteLength)
        : value instanceof CallBuffer ? new CallBytes(value) : invalid();
      if (bytes.length > max) invalid();
      return rare(8).btoa(apply(String.fromCharCode, null, bytes)).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
    };
    const decode = (s) => {
      if (typeof s !== 'string' || s.length > 22000 || !/^[\w-]*$/.test(s) || s.length % 4 === 1) throw fail('EncodingError');
      try {
        const bytes = Uint8Array.from(rare(8).atob(s.replace(/-/g, '+').replace(/_/g, '/')), (c) => c.charCodeAt(0));
        if (encode(bytes) !== s) throw fail('EncodingError');
        return bytes.buffer;
      } catch { throw fail('EncodingError'); }
    };
    const sequence = (items, convert) => {
      const out = [];
      for (const item of each(pageSequence(items))) {
        if (out.length === 64) invalid();
        listPush(out, convert(item));
      }
      return out;
    };
    const parse = (o, create) => {
      const result = { ...o, challenge: decode(o.challenge) };
      if (create) result.user = { ...o.user, id: decode(o.user.id) };
      const list = create ? 'excludeCredentials' : 'allowCredentials';
      if (o[list] !== undefined) result[list] = sequence(o[list], (v) => ({ ...v, id: decode(v.id) }));
      return result;
    };
    class AuthenticatorResponse {
      #client;
      constructor(key, data) { guardHeir(key); this.#client = decode(data.client); }
      get clientDataJSON() { return this.#client; }
    }
    class AuthenticatorAttestationResponse extends AuthenticatorResponse {
      #data; #object;
      constructor(key, data) { guard(key); super(heir, data); this.#data = data; this.#object = decode(data.object); }
      get attestationObject() { return this.#object; }
      getTransports() { return this.#data.transports?.slice() ?? ['usb']; }
      getAuthenticatorData() { return decode(this.#data.auth); }
      getPublicKeyAlgorithm() { return this.#data.alg; }
      getPublicKey() { return this.#data.spki ? decode(this.#data.spki) : null; }
    }
    class AuthenticatorAssertionResponse extends AuthenticatorResponse {
      #auth; #signature; #user;
      constructor(key, data) {
        guard(key); super(heir, data);
        this.#auth = decode(data.auth);
        this.#signature = decode(data.signature);
        this.#user = data.user == null ? null : decode(data.user);
      }
      get authenticatorData() { return this.#auth; }
      get signature() { return this.#signature; }
      get userHandle() { return this.#user; }
    }
    // A read-only probe over the same document-policy channel as assertions.
    const capabilities = () => permissions().ask(21, 'passkey-capabilities');
    class PublicKeyCredential extends Credential {
      #data; #raw; #response;
      constructor(key, data) {
        guard(key); super(heir);
        this.#data = data;
        this.#raw = decode(data.id);
        this.#response = data.object ? new AuthenticatorAttestationResponse(key, data) : new AuthenticatorAssertionResponse(key, data);
      }
      get type() { return 'public-key'; }
      get id() { return this.#data.id; }
      get rawId() { return this.#raw; }
      get response() { return this.#response; }
      get authenticatorAttachment() { return this.#data.attachment ?? 'cross-platform'; }
      getClientExtensionResults() { return this.#data.rk == null ? {} : { credProps: { rk: this.#data.rk } }; }
      toJSON() {
        const d = this.#data;
        const response = { clientDataJSON: d.client, authenticatorData: d.auth };
        if (d.object) {
          assign(response, { attestationObject: d.object, transports: this.#response.getTransports(), publicKeyAlgorithm: d.alg });
          if (d.spki) response.publicKey = d.spki;
        } else {
          response.signature = d.signature;
          if (d.user != null) response.userHandle = d.user;
        }
        return { id: d.id, rawId: d.id, type: 'public-key', authenticatorAttachment: this.authenticatorAttachment,
          clientExtensionResults: this.getClientExtensionResults(), response };
      }
      static async isUserVerifyingPlatformAuthenticatorAvailable() { return await capabilities() === 'configured'; }
      static async isConditionalMediationAvailable() { return false; }
      static async getClientCapabilities() {
        const status = await capabilities();
        const available = status === 'configured' || status === 'authorized';
        return { conditionalCreate: false, conditionalGet: false, hybridTransport: available, passkeyPlatformAuthenticator: available,
          userVerifyingPlatformAuthenticator: status === 'configured', relatedOrigins: false, 'extension:credProps': true };
      }
      static parseCreationOptionsFromJSON(o) { return parse(o, true); }
      static parseRequestOptionsFromJSON(o) { return parse(o, false); }
    }
    const interfaces = { PublicKeyCredential, AuthenticatorResponse, AuthenticatorAttestationResponse, AuthenticatorAssertionResponse };
    for (const name of each(keyInterfaces.split(' '))) tag(interfaces[name]);
    const text = (s) => s === undefined || String(s).length > 256 ? invalid() : String(s);
    const rpId = (id) => {
      if (id === undefined) return '';
      const name = text(id);
      if (!name) throw fail('SecurityError');
      return name;
    };
    const preference = (s, fallback = 'preferred') =>
      s === 'preferred' || s === 'required' || s === 'discouraged' ? s : fallback;
    const options = (create, p) => {
      const challenge = encode(p.challenge, 4096);
      if (!challenge) invalid();
      const timeout = Math.min(120000, Math.max(1, Math.trunc(Number(p.timeout) || 60000)));
      let hybrid = false;
      const ids = sequence((create ? p.excludeCredentials : p.allowCredentials) ?? [], (v) => {
        if (v.type !== 'public-key') invalid();
        if (!create) {
          const hints = sequence(v.transports ?? [], String);
          if (!hints.length || hints.includes('hybrid')) hybrid = true;
        }
        const id = encode(v.id, 1023);
        return id || invalid();
      });
      if (!create) return { challenge, timeout, ids, hybrid: !ids.length || hybrid, rp: rpId(p.rpId), uv: preference(p.userVerification ?? 'preferred') };
      const a = p.authenticatorSelection ?? {};
      const selected = a.authenticatorAttachment;
      const attachment = selected === 'platform' || selected === 'cross-platform' ? selected : '';
      const extensions = p.extensions;
      if (extensions?.enforceCredentialProtectionPolicy && extensions.credentialProtectionPolicy !== undefined)
        throw fail('NotSupportedError');
      const params = sequence(p.pubKeyCredParams, (v) => {
        if (v.type !== 'public-key') return null;
        if (!Number.isInteger(v.alg)) invalid();
        return v.alg;
      });
      const algorithms = listFilter(params, (alg) => alg !== null);
      if (params.length && !algorithms.length) throw fail('NotSupportedError');
      const uid = encode(p.user.id, 64);
      if (!uid) invalid();
      return { challenge, timeout, ids, attachment, rp: rpId(p.rp.id), name: text(p.rp.name),
        uid, username: text(p.user.name), display: text(p.user.displayName),
        algorithms: algorithms.length ? algorithms : [-7, -257], props: !!extensions?.credProps,
        rk: preference(a.residentKey, a.requireResidentKey ? 'required' : 'discouraged'),
        uv: preference(a.userVerification ?? 'preferred') };
    };
    let active = false;
    const request = async (create, o) => {
      const signal = o.signal;
      if (signal != null && !(signal instanceof the('AbortSignal'))) invalid();
      if (o.mediation === 'conditional') throw fail('NotSupportedError');
      if (o.mediation === 'silent') return null;
      if (o.mediation !== undefined && o.mediation !== 'optional' && o.mediation !== 'required') invalid();
      const data = options(create, o.publicKey);
      if (signal != null) internals.checkAbort(signal);
      if (active) throw fail('InvalidStateError');
      active = true;
      let id, timer, unwatch;
      try {
        const answer = await ownPromise(new Promise((resolve, reject) => {
          id = permissions().hold(create ? 20 : 21, resolve, stringify(data));
          if (!id) return reject(fail());
          const cancel = (reason) => {
            permissions().drop(id);
            rare(8).permission(22, id);
            reject(reason);
          };
          if (signal != null) unwatch = internals.onAbort(signal, cancel);
          timer = setTimeout(() => cancel(fail()), data.timeout);
        }));
        if (answer === null) throw fail();
        if (answer[0] !== '{') throw fail(answer);
        return new PublicKeyCredential(only, JSON.parse(answer));
      } finally {
        if (id) permissions().drop(id);
        if (timer !== undefined) clearTimeout(timer);
        unwatch?.();
        active = false;
      }
    };
    return { interfaces, request };
  };
