
  // ===== prelude_locks.js: locks that the documents and workers of an origin share =====

  // Who has which is known by `LockBook`, see locks.rs for what is said to it.
  section('LockManager Lock', () => {
    class Lock {
      #name; #mode;
      constructor(key, name, mode) { guard(key); this.#name = name; this.#mode = mode; }
      get name() { return this.#name; }
      get mode() { return this.#mode; }
    }
    tag(Lock);
    // What is asked for or held: number -> what to do with an answer.
    const open = new Map();
    let last = 0;
    const order = (kind, id, flags, name) => {
      if (!rare(6).lockOrder(kind, id, flags, name)) throw new DOMException('a document without an origin has no locks', 'SecurityError');
    };
    const giveBack = (id) => {
      if (open.delete(id)) order(1, id, 0, '');
    };
    // Who asks what there is. One question is under way at a time; those who come meanwhile wait
    // for the next one, and share its answer.
    let asking = false, curious = [];
    const askAll = () => {
      const those = curious;
      curious = [];
      asking = true;
      const id = ++last;
      open.set(id, (kind, text) => {
        open.delete(id);
        asking = false;
        if (curious.length > 0) askAll();
        for (const done of each(those)) {
          if (kind === 3) done.resolve(JSON.parse(text));
          else done.reject(new DOMException('there are too many locks', 'QuotaExceededError'));
        }
      });
      try {
        order(2, id, 0, '');
      } catch (e) {
        open.delete(id);
        asking = false;
        for (const done of each(those)) done.reject(e);
      }
    };
    internals.lockAnswered = (id, kind, text) => open.get(id)?.(kind, text);
    // Calls the function with the lock, which is held until its promise is settled.
    const hold = (id, f, lock, { resolve, reject }) => {
      let end;
      try {
        end = Promise.resolve(f(lock));
      } catch (e) {
        end = Promise.reject(e);
      }
      whenSettled(end, (value) => { giveBack(id); resolve(value); }, (e) => { giveBack(id); reject(e); });
    };
    const request = (name, options, f, done) => {
      name = `${name}`;
      f = callbackArg(f);
      const ifAvailable = !!options?.ifAvailable;
      const mode = `${options?.mode ?? 'exclusive'}`;
      const signal = options?.signal;
      const steal = !!options?.steal;
      if (mode !== 'exclusive' && mode !== 'shared') throw new TypeError(`'${mode}' is not a mode of locks`);
      if (signal !== undefined && !isA('AbortSignal', signal)) throw new TypeError('the signal is not an AbortSignal');
      const refuse = (why) => { throw new DOMException(why, 'NotSupportedError'); };
      if (name[0] === '-') refuse("names that begin with '-' are reserved");
      if (steal && ifAvailable) refuse('`steal` and `ifAvailable` exclude each other');
      if (steal && mode !== 'exclusive') refuse('only an exclusive lock can be stolen');
      if (signal !== undefined && (steal || ifAvailable)) refuse('`signal` goes with neither `steal` nor `ifAvailable`');
      if (signal?.aborted) throw signal.reason;
      const id = ++last;
      const stop = () => {
        giveBack(id);
        done.reject(signal.reason);
      };
      const leave = () => signal?.removeEventListener('abort', stop);
      open.set(id, (kind) => {
        if (kind === 0) {
          leave();
          return hold(id, f, new Lock(only, name, mode), done);
        }
        // There is nothing to give back.
        open.delete(id);
        leave();
        if (kind === 1) hold(id, f, null, done);
        else if (kind === 2) done.reject(new DOMException('the lock was stolen', 'AbortError'));
        else done.reject(new DOMException('there are too many locks', 'QuotaExceededError'));
      });
      signal?.addEventListener('abort', stop, { once: true });
      try {
        order(0, id, (mode === 'shared' ? 1 : 0) + (ifAvailable ? 2 : 0) + (steal ? 4 : 0), name);
      } catch (e) {
        open.delete(id);
        leave();
        throw e;
      }
    };
    class LockManager {
      constructor(key) { guard(key); }
      request(name, options, f) {
        const done = Promise.withResolvers();
        try {
          need(arguments, 2);
          if (arguments.length === 2) request(name, undefined, options, done);
          else request(name, options, f, done);
        } catch (e) {
          done.reject(e);
        }
        return done.promise;
      }
      query() {
        const done = Promise.withResolvers();
        listPush(curious, done);
        if (!asking) askAll();
        return done.promise;
      }
    }
    tag(LockManager);
    return { Lock, LockManager, lockManager: new LockManager(only) };
  });
