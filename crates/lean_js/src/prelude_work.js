  // ===== prelude_work.js: structured clones, message ports, workers =====

  // Few pages use any of this, so all of it is made on first use.
  const makeWork = () => {
    // ----- structured clones -----

    // What native.kind() returns.
    const [PLAIN, ARRAY, DATE, REGEXP, MAP, SET, BUFFER, VIEW, ERROR, BOXED] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9];
    const cloneError = (why) => new DOMException(why, 'DataCloneError');
    const viewName = Object.getOwnPropertyDescriptor(getPrototypeOf(Uint8Array.prototype), Symbol.toStringTag).get;
    const viewTypes = { DataView };
    for (const name of ['Int8Array', 'Uint8Array', 'Uint8ClampedArray', 'Int16Array', 'Uint16Array', 'Int32Array',
      'Uint32Array', 'Float16Array', 'Float32Array', 'Float64Array', 'BigInt64Array', 'BigUint64Array']) {
      if (window[name]) viewTypes[name] = window[name];
    }
    const errorTypes = { EvalError, RangeError, ReferenceError, SyntaxError, TypeError, URIError };
    // Interfaces that can be cloned: what they consist of, and back.
    const portable = {
      __proto__: null,
      Blob: [(b) => [internals.blobBytes(b), b.type], ([bytes, type]) => new (the('Blob'))(only, { bytes, type })],
      File: [(b) => [internals.blobBytes(b), b.type, b.name, b.lastModified],
        ([bytes, type, name, lastModified]) => new (the('File'))(only, name, { bytes, type, lastModified })],
      DOMException: [(e) => [e.message, e.name], (p) => new DOMException(...p)],
      DOMRect: [(r) => [r.x, r.y, r.width, r.height], (p) => new (the('DOMRect'))(...p)],
      DOMRectReadOnly: [(r) => [r.x, r.y, r.width, r.height], (p) => new (the('DOMRectReadOnly'))(...p)],
      DOMPoint: [(r) => [r.x, r.y, r.z, r.w], (p) => new (the('DOMPoint'))(...p)],
      DOMPointReadOnly: [(r) => [r.x, r.y, r.z, r.w], (p) => new (the('DOMPointReadOnly'))(...p)],
      ImageData: [(i) => [i.data, i.width, i.height], (p) => new (the('ImageData'))(...p)],
    };
    const interfaceOf = (v) => {
      for (let p = getPrototypeOf(v); p !== null && p !== objectPrototype; p = getPrototypeOf(p)) {
        const name = platform.get(p);
        if (name !== undefined) return name;
      }
      return null;
    };

    // How large a message may get in serialised form.
    const MAX_WIRE = 256 << 20;
    // A copy for use here; one of plain data only, to be serialised, with the
    // interfaces listed in `out.specials`; or the way back from that.
    const [HERE, OUT, IN] = [0, 1, 2];
    const copier = (mode, seen, out) => {
      const count = (n) => {
        if (mode === OUT && (out.size += n) > MAX_WIRE) throw cloneError('the message is too large');
      };
      const refuse = (v) => {
        const name = typeof v === 'object' ? `#<${interfaceOf(v) ?? 'Object'}>` : typeof v === 'symbol' ? String(v) : 'a function';
        throw cloneError(`${name} could not be cloned.`);
      };
      const keep = (v, c) => { seen.set(v, c); return c; };
      const members = (v, c) => {
        for (const k of Object.keys(v)) {
          count(k.length * 2 + 8);
          const value = copy(v[k]);
          if (k === '__proto__') defineProperty(c, k, { value, writable: true, enumerable: true, configurable: true });
          else c[k] = value;
        }
        return c;
      };
      const special = (v, name) => {
        const entry = portable[name];
        if (entry === undefined || (entry === portable.Blob || entry === portable.File) && !internals.isBlob?.(v)) refuse(v);
        const made = entry[0](v);
        if (mode === OUT) {
          const c = keep(v, {});
          out.specials.push([c, name, ...made.map(copy)]);
          return c;
        }
        return keep(v, entry[1](name === 'ImageData' ? made.map(copy) : made));
      };
      const copy = (v) => {
        const type = typeof v;
        if (type === 'string') {
          count(v.length * 2 + 8);
          return v;
        }
        if (type === 'function' || type === 'symbol') refuse(v);
        if (type === 'bigint') count(1024);
        if (type !== 'object' || v === null) return v;
        const known = seen.get(v);
        if (known !== undefined) return known;
        count(16);
        const kind = native.kind(v);
        switch (kind) {
          case PLAIN: case ERROR: {
            const name = getPrototypeOf(v) === objectPrototype ? null : interfaceOf(v);
            if (name !== null) return special(v, name);
            if (kind === PLAIN) return members(v, keep(v, {}));
            const c = keep(v, new (errorTypes[v.name] ?? Error)());
            delete c.message;
            for (const key of ['message', 'stack', 'cause']) {
              const own = Object.getOwnPropertyDescriptor(v, key);
              if (own === undefined && (key !== 'stack' || v.stack === undefined)) continue;
              const value = key === 'cause' ? copy(v.cause) : copy(`${v[key]}`);
              defineProperty(c, key, { value, writable: true, enumerable: false, configurable: true });
            }
            return c;
          }
          case ARRAY: {
            const c = keep(v, new Array(v.length));
            count(v.length * 8);
            return members(v, c);
          }
          case DATE: return keep(v, new Date(+v));
          case REGEXP:
            count(v.source.length * 2);
            return keep(v, new RegExp(v.source, v.flags));
          case MAP: {
            const c = keep(v, new Map());
            for (const [k, x] of [...v]) c.set(copy(k), copy(x));
            return c;
          }
          case SET: {
            const c = keep(v, new Set());
            for (const x of [...v]) c.add(copy(x));
            return c;
          }
          case BUFFER: {
            if (mode === IN) return v;
            if (v.detached) throw cloneError('an ArrayBuffer is detached and could not be cloned.');
            const c = new ArrayBuffer(v.byteLength, v.resizable ? { maxByteLength: v.maxByteLength } : undefined);
            new Uint8Array(c).set(new Uint8Array(v));
            if (mode === OUT) out.buffers.push(c);
            return keep(v, c);
          }
          case VIEW: {
            const buffer = copy(v.buffer);
            return keep(v, new viewTypes[apply(viewName, v, []) ?? 'DataView'](buffer, v.byteOffset, v.length ?? v.byteLength));
          }
          case BOXED: {
            const inner = v.valueOf();
            return keep(v, Object(typeof inner === 'string' ? copy(inner) : inner));
          }
          default: return refuse(v);
        }
      };
      return copy;
    };

    // The second argument of a `postMessage`: a list or a dictionary with one.
    const transferOf = (options) => {
      if (options === undefined || options === null) return [];
      if (typeof options !== 'object') throw new TypeError("the options are not of type 'object'");
      return [...(Symbol.iterator in options ? options : options.transfer) ?? []];
    };
    // Turns a value into something the native serialiser takes.
    const pack = (value, transfer) => {
      const out = { size: 0, specials: [], buffers: [] };
      const seen = new Map();
      const ports = [];
      for (const t of transfer) {
        if (typeof t === 'object' && t !== null && seen.has(t)) throw cloneError('an object is transferred twice');
        if (native.kind(t) === BUFFER) {
          if (t.detached) throw cloneError('an ArrayBuffer is detached and could not be transferred.');
          out.buffers.push(t);
          seen.set(t, t);
        } else if (internals.isPort(t)) {
          if (internals.pipeOf(t) === null) throw cloneError('a MessagePort has been transferred already');
          const c = {};
          seen.set(t, c);
          out.specials.push([c, 'MessagePort', ports.length]);
          ports.push(t);
        } else throw cloneError('a value in the list cannot be transferred');
      }
      return { plain: [copier(OUT, seen, out)(value), out.specials], buffers: out.buffers, ports };
    };
    const unpack = ([value, specials], ports) => {
      if (specials.length === 0) return value;
      const seen = new Map();
      for (const [c, name, ...made] of specials) {
        seen.set(c, name === 'MessagePort' ? ports[made[0]] : portable[name][1](made));
      }
      return copier(IN, seen)(value);
    };
    const isPrimitive = (v) => v === null || (typeof v !== 'object' && typeof v !== 'function' && typeof v !== 'symbol');
    // Copies a message for a receiver in this runtime: `{ data, ports }`.
    const clone = (value, transfer) => {
      if (transfer.length === 0) return { data: isPrimitive(value) ? value : copier(HERE, new Map())(value), ports: [] };
      const packed = pack(value, transfer);
      const plain = native.clone(packed.plain, packed.buffers);
      const ports = packed.ports.map((port) => new MessagePort(only, internals.takePipe(port)));
      return { data: unpack(plain, ports), ports };
    };
    const structuredClone = {
      structuredClone(value, options) {
        if (arguments.length === 0) throw new TypeError('1 argument required, but only 0 present');
        return clone(value, transferOf(options?.transfer)).data;
      },
    }.structuredClone;

    // ----- message ports -----

    // What is behind a port and stays when the port is transferred within the
    // runtime. Two that belong together know each other as `other`. Once one of
    // them goes to another thread, both have a native port instead: `id`.
    const newPipe = (target, id = 0) => ({ target, id, other: null, queue: [], started: false, closed: false });
    // The pipes with a native port.
    const remote = new Map();
    const fireMessage = (target, message, more) => {
      const ports = Object.freeze([...message.ports]);
      dispatch(target, new (the('MessageEvent'))('message', { ...more, data: message.data, ports }), true);
    };
    const deliverNext = (pipe) => {
      if (pipe.started && pipe.queue.length !== 0) fireMessage(pipe.target, pipe.queue.shift());
    };
    const enqueue = (pipe, message) => {
      if (pipe.started) native.task(deliverNext, pipe);
      pipe.queue.push(message);
    };
    const startPipe = (pipe) => {
      if (pipe === null || pipe.started || pipe.closed) return;
      pipe.started = true;
      pipe.queue.forEach(() => native.task(deliverNext, pipe));
      if (pipe.id !== 0) native.startPort(pipe.id);
    };
    const sendRemote = (id, data, transfer) => {
      const { plain, buffers, ports } = pack(data, transfer);
      const ids = ports.map((port) => goRemote(internals.pipeOf(port)));
      native.send(id, plain, buffers, ids);
      for (const port of ports) internals.takePipe(port);
      for (const gone of ids) remote.delete(gone);
    };
    // To the window of another frame, see `targetOf`.
    const postTo = (id, data, transfer, target) => {
      const { plain, buffers, ports } = pack(data, transfer);
      const ids = ports.map((port) => goRemote(internals.pipeOf(port)));
      native.post(id, plain, buffers, ids, target);
      for (const port of ports) internals.takePipe(port);
      for (const gone of ids) remote.delete(gone);
    };
    // Gives a pipe a native port, and its other end too. What waits moves along.
    const goRemote = (pipe) => {
      if (pipe.id !== 0) return pipe.id;
      const { other } = pipe;
      const ids = native.ports();
      const ends = [pipe, other];
      ends.forEach((end, i) => {
        if (end === null || end.closed) return native.closePort(ids[i]);
        end.id = ids[i];
        end.other = null;
        remote.set(end.id, end);
        if (end.started) native.startPort(end.id);
      });
      ends.forEach((end, i) => {
        if (end === null || end.closed) return;
        for (const { data, ports } of end.queue.splice(0)) sendRemote(ids[1 - i], data, ports);
      });
      return pipe.id;
    };
    const post = (pipe, data, options) => {
      const transfer = transferOf(options);
      if (pipe !== null && pipe.id !== 0 && !pipe.closed) {
        if (transfer.includes(pipe.target)) throw cloneError('a port cannot be sent through itself');
        return sendRemote(pipe.id, data, transfer);
      }
      if (pipe !== null && transfer.includes(pipe.target)) throw cloneError('a port cannot be sent through itself');
      const message = clone(data, transfer);
      const to = pipe?.other;
      if (to && !to.closed) enqueue(to, message);
      else for (const port of message.ports) port.close();
    };
    const closePipe = (pipe) => {
      if (pipe === null || pipe.closed) return;
      pipe.closed = true;
      pipe.queue = [];
      if (pipe.id !== 0) {
        native.closePort(pipe.id);
        remote.delete(pipe.id);
      } else if (pipe.other !== null && !pipe.other.closed) native.task(fireClose, pipe.other);
    };
    const fireClose = (pipe) => {
      if (pipe.closed) return;
      pipe.other = null;
      if (internals.isPort(pipe.target)) dispatch(pipe.target, new Event('close'), true);
    };

    class MessagePort extends EventTarget {
      #pipe;
      constructor(key, pipe) {
        guard(key);
        super();
        this.#pipe = pipe;
        pipe.target = this;
      }
      static {
        internals.isPort = (v) => typeof v === 'object' && v !== null && #pipe in v;
        internals.pipeOf = (port) => port.#pipe;
        // Leaves the port without function, for one that takes its place.
        internals.takePipe = (port) => {
          const pipe = port.#pipe;
          port.#pipe = null;
          pipe.started = false;
          return pipe;
        };
      }
      postMessage(data, options) {
        if (arguments.length === 0) throw new TypeError('1 argument required, but only 0 present');
        post(this.#pipe, data, options);
      }
      start() { startPipe(this.#pipe); }
      close() { closePipe(this.#pipe); }
    }
    defineHandlers([MessagePort.prototype], ['message', 'messageerror', 'close']);
    const onmessage = Object.getOwnPropertyDescriptor(MessagePort.prototype, 'onmessage');
    defineProperty(MessagePort.prototype, 'onmessage', {
      ...onmessage,
      set(value) {
        apply(onmessage.set, this, [value]);
        this.start();
      },
    });
    tag(MessagePort);
    class MessageChannel {
      #ports;
      constructor() {
        const [a, b] = [newPipe(null), newPipe(null)];
        a.other = b;
        b.other = a;
        this.#ports = [new MessagePort(only, a), new MessagePort(only, b)];
      }
      get port1() { return this.#ports[0]; }
      get port2() { return this.#ports[1]; }
    }
    tag(MessageChannel);

    const channels = new Map();
    const makeBroadcastChannel = () => {
      class BroadcastChannel extends EventTarget {
        #name; #id;
        constructor(name) {
          if (arguments.length === 0) throw new TypeError('1 argument required, but only 0 present');
          super();
          this.#name = `${name}`;
          this.#id = native.join(this.#name);
          channels.set(this.#id, this);
        }
        get name() { return this.#name; }
        postMessage(data) {
          if (arguments.length === 0) throw new TypeError('1 argument required, but only 0 present');
          if (this.#id === 0) throw new DOMException('the channel is closed', 'InvalidStateError');
          native.broadcast(this.#id, pack(data, []).plain);
        }
        close() {
          native.leave(this.#id);
          channels.delete(this.#id);
          this.#id = 0;
        }
      }
      defineHandlers([BroadcastChannel.prototype], ['message', 'messageerror']);
      tag(BroadcastChannel);
      return BroadcastChannel;
    };

    // ----- workers -----

    const workers = new Map();
    const makeWorker = () => {
      class Worker extends EventTarget {
        #id = 0; #pipe = null;
        constructor(url, options) {
          if (arguments.length === 0) throw new TypeError('1 argument required, but only 0 present');
          const to = native.resolve(`${url}`);
          if (to === null) throw new DOMException(`'${url}' is not a valid URL`, 'SyntaxError');
          const type = `${options?.type ?? 'classic'}`;
          if (type !== 'classic' && type !== 'module') throw new TypeError(`'${type}' is not a type of worker`);
          const [, protocol, , , , , , , , , origin] = native.url(to);
          if (protocol !== 'data:' && (origin === 'null' || origin !== ownOrigin)) {
            throw new DOMException(`the script at '${to}' has another origin`, 'SecurityError');
          }
          super();
          const blob = protocol === 'blob:' ? objectUrls.get(withoutFragment(to)) : null;
          const source = blob ? native.decode(internals.blobBytes(blob), 0, false).replace(/^\ufeff/, '') : undefined;
          const made = blob === undefined ? 'there is no such blob' : native.worker(to, type === 'module',
            `${options?.name ?? ''}`, ['same-origin', 'omit', 'include'].indexOf(`${options?.credentials}`), source);
          if (typeof made === 'string') {
            // As with connections, the object is there and reports that its
            // script cannot be loaded, so pages take the way they have for that.
            native.log(3, `no worker for ${to}: ${made}`);
            later(() => dispatch(this, new (the('ErrorEvent'))('error', { cancelable: true, message: made }), true));
            return;
          }
          this.#id = made[0];
          this.#pipe = newPipe(this, made[1]);
          workers.set(this.#id, this);
          remote.set(this.#pipe.id, this.#pipe);
          startPipe(this.#pipe);
        }
        static { internals.endWorker = (worker) => worker.#end(); }
        #end() {
          workers.delete(this.#id);
          for (const [url, owner] of blobOwners) if (owner === this.#id) forgetBlob(url);
          closePipe(this.#pipe);
        }
        postMessage(data, options) {
          if (arguments.length === 0) throw new TypeError('1 argument required, but only 0 present');
          post(this.#pipe, data, options);
        }
        terminate() {
          if (!workers.has(this.#id)) return;
          native.terminate(this.#id);
          this.#end();
        }
      }
      defineHandlers([Worker.prototype], ['message', 'messageerror', 'error']);
      tag(Worker);
      return Worker;
    };
    const makeSharedWorker = () => {
      class SharedWorker extends EventTarget {
        #port = new MessageChannel().port1;
        constructor(url) {
          if (arguments.length === 0) throw new TypeError('1 argument required, but only 0 present');
          if (native.resolve(`${url}`) === null) throw new DOMException(`'${url}' is not a valid URL`, 'SyntaxError');
          super();
          native.log(3, `SharedWorker is not supported yet: ${url}`);
          later(() => dispatch(this, new (the('ErrorEvent'))('error', { cancelable: true, message: 'workers are not supported' }), true));
        }
        get port() { return this.#port; }
      }
      defineHandlers([SharedWorker.prototype], ['error']);
      tag(SharedWorker);
      return SharedWorker;
    };

    // New ports for native ones that have arrived.
    const portsOf = (ids) => ids.map((n) => {
      const end = newPipe(null, n);
      remote.set(n, end);
      return new MessagePort(only, end);
    });
    // Something came from another thread or page, see `messages::Event`.
    const receive = (event, id, ...args) => {
      const pipe = remote.get(id);
      switch (event) {
        case 0: {
          if (pipe === undefined) return;
          const ports = portsOf(args[1]);
          const message = { data: unpack(args[0], ports), ports };
          // It may have been transferred within the runtime meanwhile.
          if (pipe.started) fireMessage(pipe.target, message);
          else pipe.queue.push(message);
          return;
        }
        case 1:
          if (pipe) dispatch(pipe.target, new (the('MessageEvent'))('messageerror'), true);
          return;
        case 2:
          remote.delete(id);
          if (pipe) fireClose(pipe);
          return;
        case 3: {
          const channel = channels.get(id);
          if (channel) fireMessage(channel, { data: unpack(args[0], []), ports: [] }, { origin: ownOrigin });
          return;
        }
        case 4: {
          const worker = workers.get(id);
          const [message, filename, lineno, colno] = args;
          return worker !== undefined && !dispatch(worker, new (the('ErrorEvent'))('error', { cancelable: true, message, filename, lineno, colno }), true);
        }
        case 6: {
          const posted = native.posted();
          if (posted === undefined) return;
          const [value, ids, origin, source] = posted;
          const ports = portsOf(ids);
          fireMessage(window, { data: unpack(value, ports), ports }, { origin, source: source === null ? null : viewOf(source) });
          return;
        }
        case 8: return internals.idbWork !== undefined && internals.idbWork();
        case 9: return internals.idbSettle();
        case 7: return restored(args[0] === null ? null : unpack(args[0], []), args[1]);
        default: {
          const worker = workers.get(id);
          if (worker) internals.endWorker(worker);
        }
      }
    };

    // ----- inside a worker -----

    // The names of a page that a worker has too, apart from those of the
    // language that were there before this script. V8 adds `WebAssembly` to each
    // context made from a snapshot.
    const workerNames = 'WebAssembly DOMException Event CustomEvent EventTarget MessageEvent ErrorEvent CloseEvent ProgressEvent '
      + 'PromiseRejectionEvent AbortSignal AbortController URL URLSearchParams TextEncoder TextDecoder '
      + 'TextEncoderStream TextDecoderStream CompressionStream DecompressionStream ReadableStream WritableStream '
      + 'TransformStream ByteLengthQueuingStrategy CountQueuingStrategy Headers Request Response fetch Blob File '
      + 'FileReader FormData Crypto crypto structuredClone atob btoa setTimeout clearTimeout setInterval '
      + 'clearInterval queueMicrotask SubtleCrypto CryptoKey Performance PerformanceEntry PerformanceMark PerformanceMeasure '
      + 'PerformanceObserver performance console MessageChannel MessagePort BroadcastChannel XMLHttpRequest '
      + 'XMLHttpRequestEventTarget XMLHttpRequestUpload WebSocket EventSource ImageData DOMRect DOMRectReadOnly '
      + 'DOMPoint DOMPointReadOnly DOMMatrix DOMMatrixReadOnly DOMQuad reportError origin isSecureContext '
      + 'crossOriginIsolated event onerror onmessage onmessageerror onunhandledrejection onrejectionhandled '
      + 'onlanguagechange onoffline ononline indexedDB IDBFactory IDBRequest IDBOpenDBRequest IDBDatabase '
      + 'IDBTransaction IDBObjectStore IDBIndex IDBCursor IDBCursorWithValue IDBKeyRange IDBRecord '
      + 'IDBVersionChangeEvent DOMStringList';
    const enterWorker = (port, name) => {
      const keep = new Set(workerNames.split(' '));
      for (const key of languageNames) keep.add(key);
      for (const key of ownKeys(window)) if (typeof key !== 'string' || !keep.has(key)) Reflect.deleteProperty(window, key);
      inWorker = true;
      const make = (cls, members) => {
        const proto = getPrototypeOf(members);
        const f = { [cls]: function () { throw new TypeError('Illegal constructor'); } }[cls];
        f.prototype = proto === objectPrototype ? {} : create(proto);
        define(f.prototype, members);
        defineProperty(f.prototype, 'constructor', { value: f, writable: true, configurable: true });
        tag(f, cls);
        expose(cls, f);
        return f.prototype;
      };
      const pageNavigator = the('navigator');
      const members = {};
      for (const key of ['userAgent', 'appVersion', 'appName', 'appCodeName', 'product', 'platform', 'language',
        'languages', 'onLine', 'hardwareConcurrency']) {
        defineProperty(members, key, { get: () => pageNavigator[key], enumerable: true, configurable: true });
      }
      const navigator = create(make('WorkerNavigator', members));
      const place = { toString() { return href; } };
      for (const key of URL_PARTS) {
        if (key !== 'username' && key !== 'password') {
          defineProperty(place, key, { get: () => parts[key], enumerable: true, configurable: true });
        }
      }
      const location = create(make('WorkerLocation', place));
      const pipe = newPipe(window, port);
      pipe.started = true;
      remote.set(port, pipe);
      const scope = make('WorkerGlobalScope', setPrototypeOf({
        get self() { return window; },
        get location() { return location; },
        get navigator() { return navigator; },
        importScripts(...urls) {
          if (native.isModule()) throw new TypeError('a module worker has no importScripts()');
          const all = urls.map((url) => native.resolve(`${url}`)
            ?? (() => { throw new DOMException(`'${url}' is not a valid URL`, 'SyntaxError'); })());
          for (const url of all) {
            const blob = objectUrls.get(withoutFragment(url));
            native.import(url, blob && native.decode(internals.blobBytes(blob), 0, false));
          }
        },
      }, EventTarget.prototype));
      setPrototypeOf(window, make('DedicatedWorkerGlobalScope', setPrototypeOf({
        postMessage(data, options) {
          if (arguments.length === 0) throw new TypeError('1 argument required, but only 0 present');
          post(pipe, data, options);
        },
        close() { native.close(); },
      }, scope)));
      expose('name', name);
    };
    return {
      structuredClone, MessagePort, MessageChannel, makeBroadcastChannel, makeWorker, makeSharedWorker,
      clone, pack, unpack, postTo, transferOf, fireMessage, receive, enterWorker,
    };
  };
  let workParts;
  const work = () => workParts ??= makeWork();
  lazy('structuredClone MessagePort MessageChannel', (name) => work()[name]);
  lazy('BroadcastChannel Worker SharedWorker', (name) => work()[`make${name}`]());
