  // ===== prelude_idb.js: IndexedDB =====

  // Few pages have databases, so all of it is made on first use. What is stored
  // and who may go on is up to `idb.rs` and `databases.rs`; keys are strings of
  // bytes here, whose order is that of the keys.
  const makeIdb = () => {
    const lent = native.part(0);
    const fail = (name, why) => { throw new DOMException(why, name); };
    const need = (args, n) => {
      if (args.length < n) throw new TypeError(`${n} argument${n > 1 ? 's' : ''} required, but only ${args.length} present`);
    };
    const whole = (value, max) => {
      value = Math.trunc(+value);
      if (!(value >= 0 && value <= max)) throw new TypeError('the number is out of range');
      return value;
    };
    const hasOwn = Object.hasOwn;
    const isObject = (x) => typeof x === 'object' && x !== null;
    // Greater than what any key is followed by.
    const END = '\xFF';
    const { 0: REVERSE, 1: UNIQUE, 2: VALUES, 3: COUNT, 4: PART } = [1, 2, 4, 8, 16];
    const NO_LIMIT = 0xFFFFFFFF;

    // ----- tasks -----

    // What happens one after the other, each in a task of its own.
    const jobs = [];
    let poked = false;
    const queueJob = (job) => {
      listPush(jobs, job);
      if (!poked) {
        poked = true;
        lent.idbPoke(0);
      }
    };
    const requests = new Map();
    const connections = new Map();
    const waiting = new Map();
    const onEvent = {
      __proto__: null,
      // See `poll` in idb.rs.
      0: (id, version) => {
        const r = requests.get(id);
        fire(r, versionEvent('blocked', version, R.wanted(r)));
      },
      1: (id, name, why) => {
        const r = requests.get(id);
        requests.delete(id);
        failed(r, new DOMException(why, name));
      },
      2: (id, version) => {
        const r = requests.get(id);
        requests.delete(id);
        R.done(r, undefined, null);
        fire(r, versionEvent('success', version, null));
      },
      3: (id, connection, version, schema, old, transaction) => {
        const r = requests.get(id);
        requests.delete(id);
        const db = new IDBDatabase(only, connection, R.name(r), version, schema);
        connections.set(connection, db);
        if (transaction === undefined) {
          R.done(r, db, null);
          fire(r, new Event('success'));
        } else upgrade(r, db, old, transaction);
      },
      4: (id, old, version) => {
        const db = connections.get(id);
        if (db !== undefined) fire(db, versionEvent('versionchange', old, version || null));
        lent.idbAcknowledge(id);
      },
      5: (id) => {
        const tx = waiting.get(id);
        waiting.delete(id);
        if (tx !== undefined) T.start(tx);
      },
      6: (id) => {
        const db = connections.get(id);
        if (db === undefined) return;
        db.close();
        fire(db, new Event('close'));
      },
    };
    // Does one thing. Returns whether there is more.
    internals.idbWork = () => {
      poked = false;
      for (const one of each(lent.idbPoll(0))) listPush(jobs, () => onEvent[one[0]](...each(listSlice(one, 1))));
      listShift(jobs)?.();
      return jobs.length > 0;
    };

    // Transactions that take requests until the microtasks of this task are
    // done.
    let active = [];
    const activate = (tx) => {
      if (active.length === 0) lent.idbSettle(0);
      listPush(active, tx);
    };
    internals.idbSettle = () => {
      const all = active;
      active = [];
      for (const tx of each(all)) T.settle(tx);
    };

    // ----- events -----

    const versionEvent = (type, oldVersion, newVersion) => new (the('IDBVersionChangeEvent'))(type, { oldVersion, newVersion });
    // What an event passes: request, transaction, database.
    const pathOf = (target) => {
      const path = [target];
      if (R.is(target)) {
        const tx = target.transaction;
        if (tx) listAdd(path, tx, tx.db);
      } else if (T.is(target)) listPush(path, target.db);
      return path;
    };
    internals.idbPath = (target) => (R.is(target) || T.is(target) ? pathOf(target) : undefined);
    // Whether nobody has prevented the default; undefined if a listener threw.
    const fire = (target, event) => {
      const before = thrown;
      const result = dispatch(target, event, true, internals, pathOf(target));
      return thrown === before ? result : undefined;
    };
    const failed = (r, error) => {
      R.done(r, undefined, error);
      return fire(r, new Event('error', { bubbles: true, cancelable: true }));
    };

    // ----- requests -----

    let R;
    class IDBRequest extends EventTarget {
      #source; #tx; #ready = false; #result; #error = null; #name; #wanted;
      constructor(key, source, tx, name, wanted) {
        guardHeir(key);
        super();
        this.#source = source;
        this.#tx = tx;
        this.#name = name;
        this.#wanted = wanted;
      }
      #check() {
        if (!this.#ready) fail('InvalidStateError', 'the request has not finished');
      }
      get result() { this.#check(); return this.#result; }
      get error() { this.#check(); return this.#error; }
      get source() { return this.#source; }
      get transaction() { return this.#tx; }
      get readyState() { return this.#ready ? 'done' : 'pending'; }
      static {
        R = {
          is: (r) => isObject(r) && #ready in r,
          name: (r) => r.#name,
          wanted: (r) => r.#wanted,
          done(r, result, error) {
            r.#ready = true;
            r.#result = result;
            r.#error = error;
          },
          again(r) { r.#ready = false; r.#result = undefined; },
          belongs(r, tx) { r.#tx = tx; },
        };
      }
    }
    defineHandlers([IDBRequest.prototype], ['success', 'error']);
    tag(IDBRequest);
    class IDBOpenDBRequest extends IDBRequest {}
    defineHandlers([IDBOpenDBRequest.prototype], ['blocked', 'upgradeneeded']);
    tag(IDBOpenDBRequest);

    const upgrade = (r, db, old, id) => {
      const tx = new IDBTransaction(only, db, 'versionchange', listMap(D.schema(db).stores, (s) => s.name), 'default', id);
      D.upgrading(db, tx, old);
      T.start(tx);
      R.done(r, db, null);
      R.belongs(r, tx);
      T.onEnd(tx, (error) => {
        D.upgrading(db, null);
        R.belongs(r, null);
        if (error === undefined && D.isOpen(db)) {
          queueJob(() => {
            // A listener for `complete` may have closed it.
            if (D.isOpen(db)) fire(r, new Event('success'));
            else failed(r, new DOMException('the connection was closed', 'AbortError'));
          });
        } else {
          db.close();
          queueJob(() => failed(r, new DOMException('the version was not changed', 'AbortError')));
        }
      });
      T.during(tx, () => fire(r, versionEvent('upgradeneeded', old, db.version)));
    };

    // ----- keys -----

    const keyOf = (value) => lent.idbKey(0, value) ?? fail('DataError', 'the value is not a valid key');
    const valueOf = (key) => (key === undefined ? undefined : lent.idbValue(0, key));

    let bounds;
    class IDBKeyRange {
      #lower; #upper; #lowerOpen; #upperOpen;
      constructor(key, lower, upper, lowerOpen, upperOpen) {
        guard(key);
        if (lower !== undefined && upper !== undefined
          && (lower > upper || (lower === upper && (lowerOpen || upperOpen)))) fail('DataError', 'the range is empty');
        this.#lower = lower;
        this.#upper = upper;
        this.#lowerOpen = !!lowerOpen;
        this.#upperOpen = !!upperOpen;
      }
      get lower() { return valueOf(this.#lower); }
      get upper() { return valueOf(this.#upper); }
      get lowerOpen() { return this.#lowerOpen; }
      get upperOpen() { return this.#upperOpen; }
      includes(key) {
        need(arguments, 1);
        key = keyOf(key);
        const { 0: start, 1: end } = bounds(this);
        return start <= key && key < end;
      }
      static only(value) {
        need(arguments, 1);
        value = keyOf(value);
        return new IDBKeyRange(only, value, value, false, false);
      }
      static lowerBound(lower, open = false) {
        need(arguments, 1);
        return new IDBKeyRange(only, keyOf(lower), undefined, open, true);
      }
      static upperBound(upper, open = false) {
        need(arguments, 1);
        return new IDBKeyRange(only, undefined, keyOf(upper), true, open);
      }
      static bound(lower, upper, lowerOpen = false, upperOpen = false) {
        need(arguments, 2);
        return new IDBKeyRange(only, keyOf(lower), keyOf(upper), lowerOpen, upperOpen);
      }
      static {
        // The first key and the first one after the range. Without the second
        // argument, everything is only a range if there is a query.
        bounds = (query, optional) => {
          if (isObject(query) && #lower in query) {
            const { 0: lower, 1: upper } = [query.#lower, query.#upper];
            return [
              lower === undefined ? '' : query.#lowerOpen ? lower + END : lower,
              upper === undefined ? END : query.#upperOpen ? upper : upper + END,
            ];
          }
          if (query === undefined || query === null) {
            if (!optional) fail('DataError', 'a key or a range is required');
            return ['', END];
          }
          const key = keyOf(query);
          return [key, key + END];
        };
      }
    }
    tag(IDBKeyRange);

    // ----- key paths -----

    const isPath = (text) => text === '' || /^[\p{ID_Start}$_][\p{ID_Continue}$\u200c\u200d]*(\.[\p{ID_Start}$_][\p{ID_Continue}$\u200c\u200d]*)*$/u.test(text);
    // A path as given, checked.
    const pathFrom = (given) => {
      if (isObject(given) && typeof given[Symbol.iterator] === 'function') {
        const list = Array.from(given, (p) => `${p}`);
        if (list.length === 0 || !listEvery(list, isPath)) fail('SyntaxError', 'the key path is not valid');
        return list;
      }
      const text = `${given}`;
      if (!isPath(text)) fail('SyntaxError', 'the key path is not valid');
      return text;
    };
    // What a path leads to in a clone, which has no getters; undefined if to
    // nothing.
    const follow = (value, path) => {
      if (path === '') return value;
      for (const name of each(path.split('.'))) {
        if (value === undefined || value === null) return undefined;
        if (hasOwn(value, name)) value = value[name];
        else if ((internals.isBlob(value) && (name === 'size' || name === 'type'))
          || (internals.isFile(value) && (name === 'name' || name === 'lastModified'))) value = value[name];
        else return undefined;
      }
      return value;
    };
    // The key at a path: undefined if there is nothing, null if it is no key.
    const keyAt = (value, path) => {
      if (typeof path === 'string') {
        const found = follow(value, path);
        return found === undefined ? undefined : lent.idbKey(0, found) ?? null;
      }
      const all = [];
      for (const p of each(path)) {
        const found = follow(value, p);
        if (found === undefined) return undefined;
        listPush(all, found);
      }
      return lent.idbKey(0, all) ?? null;
    };
    // Whether a generated key can be put there.
    const hasRoom = (value, path) => {
      const names = path.split('.');
      const last = listPop(names);
      for (const name of each(names)) {
        if (!isObject(value)) return false;
        if (!hasOwn(value, name)) return true;
        value = value[name];
      }
      return isObject(value) && last !== undefined;
    };
    const plainProperty = (value) => ({ value, writable: true, enumerable: true, configurable: true });
    const inject = (value, path, key) => {
      const names = path.split('.');
      const last = listPop(names);
      for (const name of each(names)) {
        if (!hasOwn(value, name)) defineProperty(value, name, plainProperty({}));
        value = value[name];
      }
      defineProperty(value, last, plainProperty(key));
    };
    // The entries of a value in indexes, as `idb.rs` takes them.
    const entriesOf = (value, indexes) => {
      const out = [];
      for (const { id, path, unique, multi } of each(indexes)) {
        if (multi && typeof path === 'string') {
          const found = follow(value, path);
          const keys = found === undefined ? [] : lent.idbKey(0, found, true);
          if (isArray(keys)) for (const key of each(keys)) listAdd(out, id, unique, key);
          else if (keys !== undefined) listAdd(out, id, unique, keys);
        } else {
          const key = keyAt(value, path);
          if (typeof key === 'string') listAdd(out, id, unique, key);
        }
      }
      return out;
    };
    const { pack, unpack } = work();
    const freeze = (value) => lent.idbPack(0, pack(value, [], true).plain);
    const thaw = (bytes) => unpack(lent.idbUnpack(0, bytes), []);

    // ----- databases -----

    const stringList = (list) => asList('DOMStringList', listSort(list));

    let D;
    class IDBDatabase extends EventTarget {
      #id; #name; #version; #schema; #open = true; #upgrade = null; #before;
      constructor(key, id, name, version, schema) {
        guard(key);
        super();
        this.#id = id;
        this.#name = name;
        this.#version = version;
        this.#schema = schema ? JSON.parse(schema) : { last: 0, stores: [] };
      }
      get name() { return this.#name; }
      get version() { return this.#version; }
      get objectStoreNames() { return stringList(listMap(this.#schema.stores, (s) => s.name)); }
      close() {
        if (!this.#open) return;
        this.#open = false;
        connections.delete(this.#id);
        lent.idbClose(this.#id);
      }
      #changing() {
        const tx = this.#upgrade;
        if (tx === null) fail('InvalidStateError', 'only possible while the version changes');
        T.check(tx);
        return tx;
      }
      createObjectStore(name, options) {
        need(arguments, 1);
        name = `${name}`;
        const given = options?.keyPath;
        const auto = !!options?.autoIncrement;
        const tx = this.#changing();
        const path = given === undefined || given === null ? null : pathFrom(given);
        if (listSome(this.#schema.stores, (s) => s.name === name)) fail('ConstraintError', `the object store '${name}' exists already`);
        if (auto && (path === '' || isArray(path))) fail('InvalidAccessError', 'numbers cannot be stored at this key path');
        listPush(this.#schema.stores, { id: ++this.#schema.last, name, path, auto, indexes: [] });
        return T.store(tx, name);
      }
      deleteObjectStore(name) {
        need(arguments, 1);
        name = `${name}`;
        const tx = this.#changing();
        const { stores } = this.#schema;
        const at = listFindIndex(stores, (s) => s.name === name);
        if (at < 0) fail('NotFoundError', `there is no object store '${name}'`);
        const { 0: store } = listSplice(stores, at, 1);
        T.forget(tx, store);
        const indexes = listMap(store.indexes, (i) => i.id);
        T.later(tx, (id) => lent.idbClear(id, store.id, indexes, true));
      }
      transaction(names, mode = 'readonly', options) {
        need(arguments, 1);
        const list = isObject(names) && typeof names[Symbol.iterator] === 'function'
          ? [...each(new Set(each(Array.from(names, (n) => `${n}`))))] : [`${names}`];
        mode = `${mode}`;
        if (!['readonly', 'readwrite', 'versionchange'].includes(mode)) throw new TypeError(`'${mode}' is not a valid mode`);
        const durability = `${options?.durability ?? 'default'}`;
        if (!['default', 'strict', 'relaxed'].includes(durability)) throw new TypeError(`'${durability}' is not a valid durability`);
        if (this.#upgrade !== null) fail('InvalidStateError', 'the version is changing');
        if (!this.#open) fail('InvalidStateError', 'the connection is closed');
        const stores = listMap(list, (name) => listFind(this.#schema.stores, (s) => s.name === name)
          ?? fail('NotFoundError', `there is no object store '${name}'`));
        if (list.length === 0) fail('InvalidAccessError', 'a transaction needs an object store');
        if (mode === 'versionchange') throw new TypeError('a page cannot start such a transaction');
        const id = lent.idbBegin(this.#id, listMap(stores, (s) => s.id), mode === 'readwrite');
        const tx = new IDBTransaction(only, this, mode, list, durability, id);
        waiting.set(id, tx);
        return tx;
      }
      static {
        D = {
          isOpen: (db) => db.#open,
          schema: (db) => db.#schema,
          upgrading(db, tx, old) {
            db.#upgrade = tx;
            if (tx !== null) db.#before = [old, JSON.stringify(db.#schema)];
          },
          undo(db) {
            db.#version = db.#before[0];
            db.#schema = JSON.parse(db.#before[1]);
          },
        };
      }
    }
    defineHandlers([IDBDatabase.prototype], ['abort', 'close', 'error', 'versionchange']);
    tag(IDBDatabase);

    // ----- transactions -----

    let T;
    class IDBTransaction extends EventTarget {
      #db; #mode; #names; #durability; #id; #error = null;
      // 'active', 'inactive', 'committing' or 'finished'.
      #state = 'active';
      // The run in which a value for it is cloned: the getters of that must not
      // make requests.
      #cloning = 0;
      #started = false;
      // Whether a job is on its way that takes the next of the queue.
      #busy = false;
      #queue = [];
      #stores = new Map();
      #onEnd = null;
      constructor(key, db, mode, names, durability, id) {
        guard(key);
        super();
        this.#db = db;
        this.#mode = mode;
        this.#names = names;
        this.#durability = durability;
        this.#id = id;
        activate(this);
      }
      get objectStoreNames() {
        return this.#mode === 'versionchange' && this.#state !== 'finished' ? this.#db.objectStoreNames : stringList([...each(this.#names)]);
      }
      #takes() { return this.#state === 'active' && this.#cloning !== run(); }
      get mode() { return this.#mode; }
      get durability() { return this.#durability; }
      get db() { return this.#db; }
      get error() { return this.#error; }
      objectStore(name) {
        need(arguments, 1);
        name = `${name}`;
        if (this.#state === 'finished') fail('InvalidStateError', 'the transaction is over');
        if (this.#mode !== 'versionchange' && !this.#names.includes(name)) {
          fail('NotFoundError', `the object store '${name}' is not part of the transaction`);
        }
        return this.#store(name);
      }
      #store(name) {
        const found = listFind(D.schema(this.#db).stores, (s) => s.name === name)
          ?? fail('NotFoundError', `there is no object store '${name}'`);
        let store = this.#stores.get(found.id);
        if (store === undefined) this.#stores.set(found.id, (store = new IDBObjectStore(only, this, found)));
        return store;
      }
      commit() {
        if (!this.#takes()) fail('InvalidStateError', 'the transaction takes no more requests');
        this.#state = 'committing';
        this.#next();
      }
      abort() {
        if (this.#state === 'committing' || this.#state === 'finished') fail('InvalidStateError', 'the transaction is over');
        this.#abort(null);
      }

      #abort(error) {
        this.#state = 'finished';
        this.#error = error;
        waiting.delete(this.#id);
        lent.idbAbort(this.#id);
        if (this.#mode === 'versionchange') {
          D.undo(this.#db);
          this.#names = listMap(D.schema(this.#db).stores, (s) => s.name);
          for (const { 0: id, 1: store } of each(this.#stores)) O.become(store, listFind(D.schema(this.#db).stores, (s) => s.id === id));
        }
        const rest = this.#queue;
        this.#queue = [];
        queueJob(() => {
          for (const { 0: request } of each(rest)) {
            if (request !== null) failed(request, new DOMException('the transaction was aborted', 'AbortError'));
          }
          fire(this, new Event('abort', { bubbles: true }));
          this.#onEnd?.(error);
        });
      }
      // Sees to it that a job does what is next.
      #next() {
        if (this.#busy || !this.#started) return;
        if (this.#queue.length === 0 && (this.#state === 'active' || this.#state === 'finished')) return;
        this.#busy = true;
        queueJob(() => {
          this.#busy = false;
          if (this.#state === 'finished') return;
          if (this.#queue.length > 0) this.#step();
          else if (this.#state !== 'active') this.#commit();
          this.#next();
        });
      }
      #step() {
        const { 0: request, 1: run } = listShift(this.#queue);
        let result;
        let error = null;
        try {
          result = run(this.#id);
        } catch (e) {
          error = e;
        }
        if (request === null) {
          if (error !== null) this.#abort(error);
          return;
        }
        this.#during(() => {
          if (error === null) {
            R.done(request, result, null);
            return fire(request, new Event('success')) === undefined ? undefined : false;
          }
          return failed(request, error);
        }, error);
      }
      // Script may make requests while `f` runs and until its microtasks are
      // done. The transaction ends if a listener throws, or for `error` if
      // nobody prevents that.
      #during(f, error = null) {
        if (this.#state === 'inactive') {
          this.#state = 'active';
          activate(this);
        }
        const result = f();
        if (this.#state === 'finished') return;
        if (result === undefined) this.#abort(new DOMException('a listener threw an exception', 'AbortError'));
        else if (result && error !== null) this.#abort(error);
      }
      #commit() {
        this.#state = 'committing';
        try {
          if (this.#mode === 'versionchange') lent.idbDescribe(this.#id, JSON.stringify(D.schema(this.#db)));
          lent.idbCommit(this.#id, this.#durability === 'strict');
        } catch (e) {
          this.#abort(e);
          return;
        }
        this.#state = 'finished';
        if (this.#mode === 'versionchange') this.#names = listMap(D.schema(this.#db).stores, (s) => s.name);
        fire(this, new Event('complete'));
        this.#onEnd?.();
      }
      static {
        T = {
          is: (tx) => isObject(tx) && #queue in tx,
          start(tx) { tx.#started = true; tx.#next(); },
          onEnd(tx, f) { tx.#onEnd = f; },
          during(tx, f) { tx.#during(f); },
          settle(tx) {
            if (tx.#state === 'active') tx.#state = 'inactive';
            tx.#next();
          },
          check(tx, writes) {
            if (!tx.#takes()) fail('TransactionInactiveError', 'the transaction takes no requests now');
            if (writes && tx.#mode === 'readonly') fail('ReadOnlyError', 'the transaction is only for reading');
          },
          freeze(tx, value) {
            tx.#cloning = run();
            try {
              return freeze(value);
            } finally {
              tx.#cloning = 0;
            }
          },
          isOver: (tx) => tx.#state === 'finished',
          isUpgrade: (tx) => tx.#mode === 'versionchange',
          store: (tx, name) => tx.#store(name),
          forget(tx, { id }) {
            const store = tx.#stores.get(id);
            if (store !== undefined) O.become(store, undefined);
          },
          later(tx, run) { listPush(tx.#queue, [null, run]); tx.#next(); },
          ask(tx, source, run, request = new IDBRequest(only, source, tx)) {
            listPush(tx.#queue, [request, run]);
            tx.#next();
            return request;
          },
        };
      }
    }
    defineHandlers([IDBTransaction.prototype], ['abort', 'complete', 'error']);
    tag(IDBTransaction);

    // ----- reading, the same for stores and indexes -----

    const directions = ['next', 'nextunique', 'prev', 'prevunique'];
    const flagsOf = (direction) => {
      direction = `${direction}`;
      const at = directions.indexOf(direction);
      if (at < 0) throw new TypeError(`'${direction}' is not a valid direction`);
      return (at & 1 ? UNIQUE : 0) | (at & 2 ? REVERSE : 0);
    };
    const S = {
      get: (source, range, values, what) => {
        const { 0: tx, 1: store, 2: index } = P.of(source);
        const { 0: start, 1: end } = bounds(range);
        return T.ask(tx, source, (id) => {
          const found = lent.idbScan(id, store.id, index, start, end, values ? VALUES : 0, 1);
          return found.length === 0 ? undefined : what(found, 0);
        });
      },
      // `getAll` takes a query and a count, or an object with options.
      all: (source, values, what, query, count, always) => {
        const { 0: tx, 1: store, 2: index } = P.of(source);
        let flags = values ? VALUES : 0;
        if (always || (isObject(query) && getPrototypeOf(query) !== IDBKeyRange.prototype && lent.idbKey(0, query) === undefined
          && !isArray(query) && !ArrayBuffer.isView(query))) {
          const options = query ?? {};
          query = options.query;
          count = options.count;
          if (options.direction !== undefined) flags |= flagsOf(options.direction);
        }
        const limit = count === undefined ? NO_LIMIT : whole(count, NO_LIMIT) || NO_LIMIT;
        const { 0: start, 1: end } = bounds(query, true);
        return T.ask(tx, source, (id) => {
          const found = lent.idbScan(id, store.id, index, start, end, flags, limit);
          const out = [];
          for (let i = 0; i < found.length; i += 3) listPush(out, what(found, i));
          return out;
        });
      },
      count: (source, query) => {
        const { 0: tx, 1: store, 2: index } = P.of(source);
        const { 0: start, 1: end } = bounds(query, true);
        return T.ask(tx, source, (id) => lent.idbScan(id, store.id, index, start, end, COUNT, NO_LIMIT));
      },
      cursor: (source, query, direction, values) => {
        const { 0: tx, 1: store, 2: index } = P.of(source);
        const flags = flagsOf(direction);
        const { 0: start, 1: end } = bounds(query, true);
        const request = new IDBRequest(only, source, tx);
        const cursor = new (values ? IDBCursorWithValue : IDBCursor)(heir, source, request, store, index, start, end, flags, values);
        C.go(cursor, 1);
        return request;
      },
    };
    const keyFrom = (found, i) => valueOf(found[i]);
    const primaryFrom = (found, i) => valueOf(found[i + 1]);
    const valueFrom = (found, i) => unpack(found[i + 2], []);
    const recordFrom = (found, i) => new IDBRecord(only, found[i], found[i + 1], valueFrom(found, i));

    class IDBRecord {
      #key; #primary; #value;
      constructor(key, own, primary, value) {
        guard(key);
        this.#key = valueOf(own);
        this.#primary = valueOf(primary);
        this.#value = value;
      }
      get key() { return this.#key; }
      get primaryKey() { return this.#primary; }
      get value() { return this.#value; }
    }
    tag(IDBRecord);

    // ----- object stores and indexes -----

    // The transaction, the object store and the number of the index of a
    // source, which must be in use.
    let P;
    let O;
    class IDBObjectStore {
      #tx; #own; #gone = false; #path; #indexes = new Map();
      constructor(key, tx, own) {
        guard(key);
        this.#tx = tx;
        this.#own = own;
        this.#path = own.path;
      }
      #check(writes) {
        if (this.#gone) fail('InvalidStateError', 'the object store was deleted');
        T.check(this.#tx, writes);
      }
      #changing() {
        if (!T.isUpgrade(this.#tx)) fail('InvalidStateError', 'only possible while the version changes');
        this.#check();
      }
      get name() { return this.#own.name; }
      set name(name) {
        name = `${name}`;
        this.#changing();
        if (this.#own.name === name) return;
        if (listSome(D.schema(this.#tx.db).stores, (s) => s.name === name)) fail('ConstraintError', `the object store '${name}' exists already`);
        this.#own.name = name;
      }
      get keyPath() { return this.#path; }
      get indexNames() { return stringList(listMap(this.#own.indexes, (i) => i.name)); }
      get transaction() { return this.#tx; }
      get autoIncrement() { return this.#own.auto; }
      put(value, key) { need(arguments, 1); return this.#put(value, key, false, this); }
      add(value, key) { need(arguments, 1); return this.#put(value, key, true, this); }
      #put(value, key, add, source, position) {
        this.#check(true);
        const { id: store, path, auto, indexes } = this.#own;
        const inside = path !== null;
        if (position === undefined) {
          if (inside && key !== undefined) fail('DataError', 'the key is in the value');
          if (!inside && !auto && key === undefined) fail('DataError', 'a key is required');
          if (key !== undefined) key = keyOf(key);
        }
        let bytes = T.freeze(this.#tx, value);
        value = undefined;
        if (inside || indexes.length > 0) value = thaw(bytes);
        if (inside) {
          key = keyAt(value, path);
          if (key === null) fail('DataError', 'the value at the key path is not a valid key');
          if (key === undefined && !(auto && position === undefined && hasRoom(value, path))) {
            fail('DataError', 'there is no key at the key path');
          }
          if (position !== undefined && key !== position) fail('DataError', 'the key must stay the same');
        } else if (position !== undefined) key = position;
        const make = key === undefined;
        const known = [...each(indexes)];
        const entries = make && inside ? undefined : entriesOf(value, known);
        if (!(make && inside)) value = undefined;
        return T.ask(this.#tx, source, (id) => {
          let list = entries;
          if (make) {
            const next = lent.idbGenerator(id, store);
            if (next > 2 ** 53) fail('ConstraintError', 'there are no more numbers');
            lent.idbGenerator(id, store, next + 1);
            key = lent.idbKey(0, next);
            if (inside) {
              inject(value, path, next);
              bytes = freeze(value);
              list = entriesOf(value, known);
            }
          } else if (auto && position === undefined) {
            const number = valueOf(key);
            if (typeof number === 'number' && number >= lent.idbGenerator(id, store)) {
              lent.idbGenerator(id, store, Math.min(Math.floor(number), 2 ** 53) + (number >= 2 ** 53 ? 2 : 1));
            }
          }
          lent.idbPut(id, store, key, bytes, list, add);
          return valueOf(key);
        });
      }
      delete(query) {
        need(arguments, 1);
        this.#check(true);
        const { 0: start, 1: end } = bounds(query);
        const { id: store } = this.#own;
        return T.ask(this.#tx, this, (id) => lent.idbDelete(id, store, start, end));
      }
      clear() {
        this.#check(true);
        const { id: store, indexes } = this.#own;
        const ids = listMap(indexes, (i) => i.id);
        return T.ask(this.#tx, this, (id) => lent.idbClear(id, store, ids, false));
      }
      get(query) { need(arguments, 1); return S.get(this, query, true, valueFrom); }
      getKey(query) { need(arguments, 1); return S.get(this, query, false, primaryFrom); }
      getAll(query, count) { return S.all(this, true, valueFrom, query, count); }
      getAllKeys(query, count) { return S.all(this, false, primaryFrom, query, count); }
      getAllRecords(options) { return S.all(this, true, recordFrom, options, undefined, true); }
      count(query) { return S.count(this, query); }
      openCursor(query, direction = 'next') { return S.cursor(this, query, direction, true); }
      openKeyCursor(query, direction = 'next') { return S.cursor(this, query, direction, false); }
      index(name) {
        need(arguments, 1);
        name = `${name}`;
        if (this.#gone || T.isOver(this.#tx)) fail('InvalidStateError', 'the object store is not in use');
        const own = listFind(this.#own.indexes, (i) => i.name === name) ?? fail('NotFoundError', `there is no index '${name}'`);
        let index = this.#indexes.get(own.id);
        if (index === undefined) this.#indexes.set(own.id, (index = new IDBIndex(only, this, own)));
        return index;
      }
      createIndex(name, keyPath, options) {
        need(arguments, 2);
        name = `${name}`;
        const unique = !!options?.unique;
        const multi = !!options?.multiEntry;
        const given = isObject(keyPath) && typeof keyPath[Symbol.iterator] === 'function' ? Array.from(keyPath, (p) => `${p}`) : `${keyPath}`;
        this.#changing();
        if (listSome(this.#own.indexes, (i) => i.name === name)) fail('ConstraintError', `the index '${name}' exists already`);
        const path = pathFrom(given);
        if (multi && isArray(path)) fail('InvalidAccessError', 'an index of this kind needs a single key path');
        const own = { id: ++D.schema(this.#tx.db).last, name, path, unique, multi };
        listPush(this.#own.indexes, own);
        const { id: store } = this.#own;
        T.later(this.#tx, (id) => {
          let start = '';
          for (;;) {
            const found = lent.idbScan(id, store, 0, start, END, VALUES | PART, 500);
            if (found.length === 0) return;
            for (let i = 0; i < found.length; i += 3) {
              const entries = entriesOf(valueFrom(found, i), [own]);
              if (entries.length > 0) lent.idbIndex(id, store, found[i], entries);
            }
            start = found[found.length - 3] + END;
          }
        });
        return this.index(name);
      }
      deleteIndex(name) {
        need(arguments, 1);
        name = `${name}`;
        this.#changing();
        const { indexes } = this.#own;
        const at = listFindIndex(indexes, (i) => i.name === name);
        if (at < 0) fail('NotFoundError', `there is no index '${name}'`);
        const { 0: own } = listSplice(indexes, at, 1);
        const index = this.#indexes.get(own.id);
        if (index !== undefined) P.become(index, undefined);
        T.later(this.#tx, (id) => lent.idbDropIndex(id, own.id));
      }
      static {
        O = {
          is: (s) => #own in s,
          own: (s) => s.#own,
          check: (s) => s.#check(),
          isGone: (s) => s.#gone,
          write: (s, ...args) => s.#put(...each(args)),
          // After an upgrade that was aborted, or when it is deleted.
          become(s, own) {
            if (own === undefined) {
              s.#gone = true;
              s.#own = { ...s.#own, indexes: [] };
            } else {
              s.#gone = false;
              s.#own = own;
            }
            for (const { 0: id, 1: index } of each(s.#indexes)) P.become(index, listFind(s.#own.indexes, (i) => i.id === id));
          },
        };
      }
    }
    tag(IDBObjectStore);

    class IDBIndex {
      #store; #own; #gone = false; #path;
      constructor(key, store, own) {
        guard(key);
        this.#store = store;
        this.#own = own;
        this.#path = own.path;
      }
      get name() { return this.#own.name; }
      set name(name) {
        name = `${name}`;
        const tx = this.#store.transaction;
        if (!T.isUpgrade(tx)) fail('InvalidStateError', 'only possible while the version changes');
        P.of(this);
        if (this.#own.name === name) return;
        if (listSome(O.own(this.#store).indexes, (i) => i.name === name)) fail('ConstraintError', `the index '${name}' exists already`);
        this.#own.name = name;
      }
      get objectStore() { return this.#store; }
      get keyPath() { return this.#path; }
      get multiEntry() { return this.#own.multi; }
      get unique() { return this.#own.unique; }
      get(query) { need(arguments, 1); return S.get(this, query, true, valueFrom); }
      getKey(query) { need(arguments, 1); return S.get(this, query, false, primaryFrom); }
      getAll(query, count) { return S.all(this, true, valueFrom, query, count); }
      getAllKeys(query, count) { return S.all(this, false, primaryFrom, query, count); }
      getAllRecords(options) { return S.all(this, true, recordFrom, options, undefined, true); }
      count(query) { return S.count(this, query); }
      openCursor(query, direction = 'next') { return S.cursor(this, query, direction, true); }
      openKeyCursor(query, direction = 'next') { return S.cursor(this, query, direction, false); }
      static {
        P = {
          of(source) {
            if (O.is(source)) {
              O.check(source);
              return [source.transaction, O.own(source), 0];
            }
            if (source.#gone) fail('InvalidStateError', 'the index was deleted');
            O.check(source.#store);
            return [source.#store.transaction, O.own(source.#store), source.#own.id];
          },
          become(index, own) {
            index.#gone = own === undefined;
            if (own !== undefined) index.#own = own;
          },
        };
      }
    }
    tag(IDBIndex);

    // ----- cursors -----

    let C;
    class IDBCursor {
      #source; #request; #store; #index; #start; #end; #flags; #values;
      #at; #primary; #key; #primaryKey;
      // Whether it is at a record, and nothing is on its way.
      #here = false;
      constructor(key, source, request, store, index, start, end, flags, values) {
        guardHeir(key);
        this.#source = source;
        this.#request = request;
        this.#store = store;
        this.#index = index;
        this.#start = start;
        this.#end = end;
        this.#flags = flags;
        this.#values = values;
      }
      get source() { return this.#source; }
      get direction() { return directions[(this.#flags & UNIQUE ? 1 : 0) + (this.#flags & REVERSE ? 2 : 0)]; }
      get key() { return this.#key; }
      get primaryKey() { return this.#primaryKey; }
      get request() { return this.#request; }
      #check(writes) {
        const store = this.#index === 0 ? this.#source : this.#source.objectStore;
        const tx = store.transaction;
        T.check(tx, writes);
        P.of(this.#source);
        if (!this.#here) fail('InvalidStateError', 'the cursor is not at a record');
        return [tx, store];
      }
      advance(count) {
        need(arguments, 1);
        count = whole(count, NO_LIMIT);
        if (count === 0) throw new TypeError('the count must not be 0');
        this.#check();
        this.#go(count);
      }
      continue(key) {
        this.#check();
        if (key !== undefined) {
          key = keyOf(key);
          if (this.#flags & REVERSE ? key >= this.#at : key <= this.#at) fail('DataError', 'the key is not ahead of the cursor');
        }
        this.#go(1, key);
      }
      continuePrimaryKey(key, primary) {
        need(arguments, 2);
        const store = this.#index === 0 ? this.#source : this.#source.objectStore;
        T.check(store.transaction);
        P.of(this.#source);
        if (this.#index === 0 || this.#flags & UNIQUE) fail('InvalidAccessError', 'only possible for an index and all of its records');
        this.#check();
        const to = keyOf(key) + keyOf(primary);
        const at = this.#at + this.#primary;
        if (this.#flags & REVERSE ? to >= at : to <= at) fail('DataError', 'the keys are not ahead of the cursor');
        this.#go(1, to);
      }
      #go(count, to) {
        if (this.#here) {
          // From behind the current record.
          const at = this.#flags & UNIQUE || this.#index === 0 ? this.#at : this.#at + this.#primary;
          if (this.#flags & REVERSE) this.#end = at;
          else this.#start = at + END;
        }
        if (to !== undefined) {
          if (this.#flags & REVERSE) this.#end = to + END < this.#end ? to + END : this.#end;
          else this.#start = to > this.#start ? to : this.#start;
        }
        this.#here = false;
        const tx = (this.#index === 0 ? this.#source : this.#source.objectStore).transaction;
        if (this.#request.readyState === 'done') R.again(this.#request);
        T.ask(tx, this.#source, (id) => this.#move(id, count), this.#request);
      }
      // Returns the cursor, or null at the end.
      #move(id, count) {
        for (let left = count - 1; left > 0;) {
          const some = Math.min(left, 1000);
          const found = lent.idbScan(id, this.#store.id, this.#index, this.#start, this.#end, this.#flags, some);
          if (found.length < some * 3) return this.#stop();
          const { 0: key, 1: primary } = listSlice(found, -3);
          const at = this.#flags & UNIQUE || this.#index === 0 ? key : key + primary;
          if (this.#flags & REVERSE) this.#end = at;
          else this.#start = at + END;
          left -= some;
        }
        const found = lent.idbScan(id, this.#store.id, this.#index, this.#start, this.#end, this.#flags | (this.#values ? VALUES : 0), 1);
        if (found.length === 0) return this.#stop();
        [this.#at, this.#primary] = each(found);
        this.#key = valueOf(this.#at);
        this.#primaryKey = this.#index === 0 ? this.#key : valueOf(this.#primary);
        if (this.#values) V.set(this, valueFrom(found, 0));
        this.#here = true;
        return this;
      }
      #stop() {
        this.#key = this.#primaryKey = undefined;
        if (this.#values) V.set(this, undefined);
        return null;
      }
      update(value) {
        need(arguments, 1);
        const { 1: store } = this.#check(true);
        if (!this.#values) fail('InvalidStateError', 'the cursor has no values');
        return O.write(store, value, undefined, false, this, this.#primary);
      }
      delete() {
        const { 0: tx } = this.#check(true);
        if (!this.#values) fail('InvalidStateError', 'the cursor has no values');
        const { 0: store, 1: key } = [this.#store.id, this.#primary];
        return T.ask(tx, this, (id) => lent.idbDelete(id, store, key, key + END));
      }
      static {
        C = { go(cursor, count) { cursor.#go(count); } };
      }
    }
    tag(IDBCursor);
    let V;
    class IDBCursorWithValue extends IDBCursor {
      #value;
      get value() { return this.#value; }
      static {
        V = { set(cursor, value) { cursor.#value = value; } };
      }
    }
    tag(IDBCursorWithValue);

    // ----- the factory -----

    const start = (name, version, wanted) => {
      const r = new IDBOpenDBRequest(heir, null, null, name, wanted);
      let id;
      try {
        id = lent.idbOpen(version, name);
      } catch (e) {
        if (e.name === 'SecurityError') throw e;
        queueJob(() => failed(r, e));
        return r;
      }
      requests.set(id, r);
      return r;
    };
    class IDBFactory {
      constructor(key) { guard(key); }
      open(name, version) {
        need(arguments, 1);
        name = `${name}`;
        if (version !== undefined) {
          version = whole(version, Number.MAX_SAFE_INTEGER);
          if (version === 0) throw new TypeError('the version must not be 0');
        }
        return start(name, version ?? 0, version ?? 1);
      }
      deleteDatabase(name) {
        need(arguments, 1);
        return start(`${name}`, -1, null);
      }
      async databases() {
        const list = lent.idbNames(0);
        const out = [];
        for (let i = 0; i < list.length; i += 2) if (list[i] !== internals.cacheName) listPush(out, { name: list[i], version: list[i + 1] });
        return out;
      }
      cmp(a, b) {
        need(arguments, 2);
        [a, b] = each([keyOf(a), keyOf(b)]);
        return a < b ? -1 : a > b ? 1 : 0;
      }
    }
    tag(IDBFactory);

    return {
      IDBFactory, IDBRequest, IDBOpenDBRequest, IDBDatabase, IDBTransaction, IDBObjectStore, IDBIndex, IDBCursor,
      IDBCursorWithValue, IDBKeyRange, IDBRecord, indexedDB: new IDBFactory(only),
    };
  };
  section('IDBFactory IDBRequest IDBOpenDBRequest IDBDatabase IDBTransaction IDBObjectStore IDBIndex IDBCursor '
    + 'IDBCursorWithValue IDBKeyRange IDBRecord', makeIdb);
  section('indexedDB', makeIdb, true);
