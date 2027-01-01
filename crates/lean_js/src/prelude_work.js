  // ===== prelude_work.js: structured clones, message ports, workers =====

  const { setTimeout: inTime } = window;
  // Few pages use any of this, so all of it is made on first use.
  const makeWork = () => {
    // ----- structured clones -----

    // What native.kind() returns.
    const { 0: PLAIN, 1: ARRAY, 2: DATE, 3: REGEXP, 4: MAP, 5: SET, 6: BUFFER, 7: VIEW, 8: ERROR, 9: BOXED } = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9];
    const cloneError = (why) => new DOMException(why, 'DataCloneError');
    const viewName = getOwnPropertyDescriptor(getPrototypeOf(Uint8Array.prototype), Symbol.toStringTag).get;
    const viewTypes = { DataView };
    for (const name of each(['Int8Array', 'Uint8Array', 'Uint8ClampedArray', 'Int16Array', 'Uint16Array', 'Int32Array',
      'Uint32Array', 'Float16Array', 'Float32Array', 'Float64Array', 'BigInt64Array', 'BigUint64Array'])) {
      if (window[name]) viewTypes[name] = window[name];
    }
    const errorTypes = { EvalError, RangeError, ReferenceError, SyntaxError, TypeError, URIError };
    // Files and folders. Only a database can have those of the user.
    const handles = [(h) => internals.handleParts(h), (p) => (the('FileSystemHandle'), internals.handleFrom(p))];
    // Interfaces that can be cloned: what they consist of, and back.
    const portable = {
      __proto__: null,
      FileList: [(list) => [listSlice(list, 0, recordOf(list, 'FileList').length)],
        ({ 0: files }) => freeze(asList('FileList', files))],
      Blob: [(b) => [internals.blobBytes(b), b.type], ({ 0: bytes, 1: type }) => new (the('Blob'))(only, { bytes, type })],
      File: [(b) => [internals.blobBytes(b), b.type, b.name, b.lastModified],
        ({ 0: bytes, 1: type, 2: name, 3: lastModified }) => new (the('File'))(only, name, { bytes, type, lastModified })],
      DOMException: [(e) => [e.message, e.name], (p) => new DOMException(...each(p))],
      DOMRect: [(r) => [r.x, r.y, r.width, r.height], (p) => new (the('DOMRect'))(...each(p))],
      DOMRectReadOnly: [(r) => [r.x, r.y, r.width, r.height], (p) => new (the('DOMRectReadOnly'))(...each(p))],
      DOMPoint: [(r) => [r.x, r.y, r.z, r.w], (p) => new (the('DOMPoint'))(...each(p))],
      DOMPointReadOnly: [(r) => [r.x, r.y, r.z, r.w], (p) => new (the('DOMPointReadOnly'))(...each(p))],
      FileSystemFileHandle: handles,
      FileSystemDirectoryHandle: handles,
      ImageData: [(i) => [i.data, i.width, i.height], (p) => new (the('ImageData'))(...each(p))],
      ImageBitmap: [(b) => canvas2d().bitmapParts(b), (p) => canvas2d().bitmapFrom(...each(p))],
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
    const { 0: HERE, 1: OUT, 2: IN } = [0, 1, 2];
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
        for (const k of each(Object.keys(v))) {
          count(k.length * 2 + 8);
          const value = copy(v[k]);
          if (k === '__proto__') defineProperty(c, k, { value, writable: true, enumerable: true, configurable: true });
          else c[k] = value;
        }
        return c;
      };
      const special = (v, name) => {
        const entry = portable[name];
        if (entry === undefined || (entry === portable.Blob || entry === portable.File) && !internals.isBlob(v)) refuse(v);
        if (entry === handles) {
          if (mode === HERE) {
            const again = internals.handleAgain(v);
            if (again === undefined) refuse(v);
            return keep(v, again);
          }
          if (!out.keeps && !internals.isOwnHandle(v)) refuse(v);
        }
        const made = entry[0](v);
        if (made === undefined) refuse(v);
        if (mode === OUT) {
          const c = keep(v, {});
          listPush(out.specials, [c, name, ...each(listMap(made, copy))]);
          return c;
        }
        return keep(v, entry[1](name === 'ImageData' || name === 'FileList' ? listMap(made, copy) : made));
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
            for (const key of each(['message', 'stack', 'cause'])) {
              const own = getOwnPropertyDescriptor(v, key);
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
            const c = keep(v, new PageMap());
            for (const { 0: k, 1: x } of each([...each(v)])) c.set(copy(k), copy(x));
            return c;
          }
          case SET: {
            const c = keep(v, new PageSet());
            for (const x of each([...each(v)])) c.add(copy(x));
            return c;
          }
          case BUFFER: {
            if (mode === IN) return v;
            if (v.detached) throw cloneError('an ArrayBuffer is detached and could not be cloned.');
            const c = new ArrayBuffer(v.byteLength, v.resizable ? { maxByteLength: v.maxByteLength } : undefined);
            new Uint8Array(c).set(new Uint8Array(v));
            if (mode === OUT) listPush(out.buffers, c);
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
      const list = iterator in options ? options : options.transfer;
      return list == null ? [] : [...each(pageSequence(list))];
    };
    // Turns a value into something the native serialiser takes. `keeps`: it is for a database.
    const pack = (value, transfer, keeps = false) => {
      const out = { size: 0, specials: [], buffers: [], keeps };
      const seen = new Map();
      const ports = [];
      // What is taken from script once all could be copied.
      const after = [], handles = [];
      for (const t of each(transfer)) {
        if (typeof t === 'object' && t !== null && seen.has(t)) throw cloneError('an object is transferred twice');
        if (native.kind(t) === BUFFER) {
          if (t.detached) throw cloneError('an ArrayBuffer is detached and could not be transferred.');
          listPush(out.buffers, t);
          seen.set(t, t);
        } else if (internals.isPort(t)) {
          if (internals.pipeOf(t) === null) throw cloneError('a MessagePort has been transferred already');
          const c = {};
          seen.set(t, c);
          listPush(out.specials, [c, 'MessagePort', ports.length]);
          listPush(ports, t);
        } else if (internals.sourceHandle?.(t)) {
          const handle = internals.sourceHandle(t);
          if (!handle.pipe || handle.pipe.closed || handle.assigned || handle.used) throw cloneError('the MediaSourceHandle is detached or in use');
          const c = {};
          seen.set(t, c);
          listPush(out.specials, [c, 'MediaSourceHandle', ports.length]);
          listPush(ports, new MessagePort(only, handle.pipe));
          listPush(handles, handle);
        } else if (canvasParts?.isBitmap(t)) {
          const c = {};
          const { 0: width, 1: height, 2: data } = canvasParts.bitmapParts(t);
          seen.set(t, c);
          if (data !== null) listPush(out.buffers, data.buffer);
          listPush(out.specials, [c, 'ImageBitmap', width, height, data]);
          listPush(after, () => canvasParts.closeBitmap(t));
        } else if (canvasParts?.isOffscreen(t)) {
          const c = {};
          const { 0: width, 1: height, 2: pipe } = canvasParts.canvasParts(t);
          seen.set(t, c);
          listPush(out.specials, [c, 'OffscreenCanvas', width, height, pipe === null ? -1 : ports.length]);
          if (pipe !== null) listPush(ports, new MessagePort(only, pipe));
          listPush(after, () => canvasParts.leaveCanvas(t));
        } else throw cloneError('a value in the list cannot be transferred');
      }
      const plain = [copier(OUT, seen, out)(value), out.specials];
      // Copying can run getters that transfer a handle themselves.
      for (const handle of each(handles)) {
        if (!handle.pipe || handle.pipe.closed || handle.assigned || handle.used) throw cloneError('the MediaSourceHandle was already transferred');
      }
      const commit = () => {
        listEach(after, (f) => f());
        for (const handle of each(handles)) internals.detachSource(handle);
      };
      return { plain, buffers: out.buffers, ports, restricted: handles.length !== 0, commit };
    };
    // Takes the pipes of canvases out of `ports`, as script gets those. The canvases go into `moved`.
    const unpack = ({ 0: value, 1: specials }, ports, moved = []) => {
      if (specials.length === 0) return value;
      const seen = new Map();
      const pipes = [];
      for (const one of each(specials)) {
        const [c, name, ...made] = each(one);
        if (name === 'MediaSourceHandle') {
          if (!takesSources) throw cloneError('MediaSource is unavailable');
          const port = ports[made[0]];
          listPush(pipes, port);
          const handle = new (the('MediaSourceHandle'))(only, internals.takePipe(port));
          listPush(moved, handle);
          seen.set(c, handle);
        } else if (name === 'OffscreenCanvas') {
          const port = made[2] < 0 ? null : ports[made[2]];
          if (port !== null) listPush(pipes, port);
          const canvas = canvas2d().canvasFrom(made[0], made[1], port === null ? null : internals.takePipe(port));
          listPush(moved, canvas);
          seen.set(c, canvas);
        } else if (name === 'FileList') {
          // File records precede their list, including files also sent separately.
          seen.set(c, portable.FileList[1]([listMap(made[0], (file) => seen.get(file))]));
        } else seen.set(c, name === 'MessagePort' ? ports[made[0]] : portable[name][1](made));
      }
      for (const port of each(pipes)) listSplice(ports, listIndexOf(ports, port), 1);
      return copier(IN, seen)(value);
    };
    const isPrimitive = (v) => v === null || (typeof v !== 'object' && typeof v !== 'function' && typeof v !== 'symbol');
    // Copies a message for a receiver in this runtime: `{ data, ports }`.
    const clone = (value, transfer) => {
      if (transfer.length === 0) return { data: isPrimitive(value) ? value : copier(HERE, new Map())(value), ports: [] };
      const packed = pack(value, transfer);
      const plain = native.clone(packed.plain, packed.buffers);
      packed.commit();
      const ports = listMap(packed.ports, (port) => new MessagePort(only, internals.takePipe(port)));
      const moved = [];
      return { data: unpack(plain, ports, moved), ports, moved };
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
    const newPipe = (target, id = 0) => ({ target, id, other: null, queue: [], started: false, closed: false, hear: null, show: null });
    // `hear` is there if it is not for script: it gets the messages, and null when the other end is closed.
    // The pipes with a native port.
    const remote = new Map();
    const fireMessage = (target, message, more) => {
      const ports = freeze([...each(message.ports)]);
      dispatch(target, new (the('MessageEvent'))('message', { ...more, data: message.data, ports }), true);
    };
    const tell = (pipe, message) => (pipe.hear === null ? fireMessage(pipe.target, message) : pipe.hear(message));
    const deliverNext = (pipe) => {
      if (pipe.started && pipe.queue.length !== 0) tell(pipe, listShift(pipe.queue));
    };
    const enqueue = (pipe, message) => {
      if (pipe.started) native.task(deliverNext, pipe);
      listPush(pipe.queue, message);
    };
    const startPipe = (pipe) => {
      if (pipe === null || pipe.started || pipe.closed) return;
      pipe.started = true;
      listEach(pipe.queue, () => native.task(deliverNext, pipe));
      if (pipe.id !== 0) rare(6).startPort(pipe.id);
    };
    const sendRemote = (id, data, transfer) => {
      const { plain, buffers, ports, restricted, commit } = pack(data, transfer);
      const ids = listMap(ports, (port) => goRemote(internals.pipeOf(port)));
      rare(6).send(id, plain, buffers, ids, restricted);
      commit();
      for (const port of each(ports)) internals.takePipe(port);
      for (const gone of each(ids)) remote.delete(gone);
    };
    // To the window of another frame, see `targetOf`.
    const postTo = (id, data, transfer, target) => {
      const { plain, buffers, ports, restricted, commit } = pack(data, transfer);
      const ids = listMap(ports, (port) => goRemote(internals.pipeOf(port)));
      rare(6).post(id, plain, buffers, ids, target, restricted);
      commit();
      for (const port of each(ports)) internals.takePipe(port);
      for (const gone of each(ids)) remote.delete(gone);
    };
    // Gives a pipe a native port, and its other end too. What waits moves along.
    const goRemote = (pipe) => {
      if (pipe.id !== 0) return pipe.id;
      const { other } = pipe;
      const ids = rare(6).ports();
      const ends = [pipe, other];
      listEach(ends, (end, i) => {
        if (end === null || end.closed) return rare(6).closePort(ids[i]);
        end.id = ids[i];
        end.other = null;
        remote.set(end.id, end);
        if (end.started) rare(6).startPort(end.id);
      });
      listEach(ends, (end, i) => {
        if (end === null || end.closed) return;
        for (const { data, ports, moved = [] } of each(listSplice(end.queue, 0))) sendRemote(ids[1 - i], data, listConcat(ports, moved));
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
      else for (const port of each(message.ports)) port.close();
    };
    // The same for natives that take a message along: `use` gets what to give them.
    const outgoing = (data, options, use) => {
      const { plain, buffers, ports, restricted, commit } = pack(data, transferOf(options));
      const ids = listMap(ports, (port) => goRemote(internals.pipeOf(port)));
      use(plain, buffers, ids, restricted);
      commit();
      for (const port of each(ports)) internals.takePipe(port);
      for (const gone of each(ids)) remote.delete(gone);
    };
    const closePipe = (pipe) => {
      if (pipe === null || pipe.closed) return;
      pipe.closed = true;
      pipe.queue = [];
      if (pipe.id !== 0) {
        rare(6).closePort(pipe.id);
        remote.delete(pipe.id);
      } else if (pipe.other !== null && !pipe.other.closed) {
        // Internal canvas listeners only unlink their peer. They need no task slot.
        if (pipe.other.hear !== null) fireClose(pipe.other);
        else native.task(fireClose, pipe.other);
      }
    };
    const fireClose = (pipe) => {
      if (pipe.closed) return;
      pipe.other = null;
      if (pipe.hear !== null) return pipe.hear(null);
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
          pipe.hear = null;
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
    const onmessage = getOwnPropertyDescriptor(MessagePort.prototype, 'onmessage');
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
        const { 0: a, 1: b } = [newPipe(null), newPipe(null)];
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
          this.#id = rare(6).join(this.#name);
          channels.set(this.#id, this);
        }
        get name() { return this.#name; }
        postMessage(data) {
          if (arguments.length === 0) throw new TypeError('1 argument required, but only 0 present');
          if (this.#id === 0) throw new DOMException('the channel is closed', 'InvalidStateError');
          rare(6).broadcast(this.#id, pack(data, []).plain);
        }
        close() {
          rare(6).leave(this.#id);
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
        constructor(url, options, key = undefined, rate = undefined) {
          if (arguments.length === 0) throw new TypeError('1 argument required, but only 0 present');
          if (key !== only) url = typed('TrustedScriptURL', url, 'Worker constructor');
          const to = native.resolve(`${url}`);
          if (to === null) throw new DOMException(`'${url}' is not a valid URL`, 'SyntaxError');
          const { credentials = 'same-origin', name = '', type = 'classic' } = options ?? {};
          const mode = listIndexOf(['same-origin', 'omit', 'include'], `${credentials}`);
          if (mode < 0) throw new TypeError('invalid worker credentials');
          const workerName = `${name}`;
          const kind = `${type}`;
          if (kind !== 'classic' && kind !== 'module') throw new TypeError(`'${kind}' is not a type of worker`);
          // From here on nothing that a page can replace: another script than
          // the one that was admitted could run.
          const parts = native.url(to);
          const protocol = parts[1];
          const origin = parts[10];
          if (key !== only && protocol !== 'data:' && (origin === 'null' || origin !== ownOrigin)) {
            throw new DOMException(`the script at '${to}' has another origin`, 'SecurityError');
          }
          super();
          const blob = protocol === 'blob:' ? objectUrls.get(beforeHash(to)) : null;
          let source = blob ? native.decode(internals.blobBytes(blob), 0, false) : undefined;
          if (blob && begins(source, '\ufeff')) source = apply(cut, source, [1]);
          const made = blob === undefined ? 'there is no such blob' : rare(6).worker(to, kind === 'module',
            workerName, mode, source, key === only ? rate : undefined, secureContext);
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
        static {
          internals.endWorker = (worker) => worker.#end();
          internals.workerId = (worker) => worker.#id;
          internals.toWorker = (worker, data, transfer) => post(worker.#pipe, data, transfer);
        }
        #end() {
          workers.delete(this.#id);
          for (const { 0: url, 1: owner } of each(blobOwners)) if (owner === this.#id) forgetBlob(url);
          closePipe(this.#pipe);
        }
        postMessage(data, options) {
          if (arguments.length === 0) throw new TypeError('1 argument required, but only 0 present');
          post(this.#pipe, data, options);
        }
        terminate() {
          if (!workers.has(this.#id)) return;
          rare(6).terminate(this.#id);
          this.#end();
        }
      }
      defineHandlers([Worker.prototype], ['message', 'messageerror', 'error']);
      tag(Worker);
      return Worker;
    };
    const makeSharedWorker = () => {
      class SharedWorker extends EventTarget {
        #port;
        constructor(url, options) {
          if (arguments.length === 0) throw new TypeError('1 argument required, but only 0 present');
          url = typed('TrustedScriptURL', url, 'SharedWorker constructor');
          const to = native.resolve(`${url}`);
          if (to === null) throw new DOMException(`'${url}' is not a valid URL`, 'SyntaxError');
          const isDictionary = options === undefined || options === null || typeof options === 'object' || typeof options === 'function';
          const name = isDictionary ? `${options?.name ?? ''}` : `${options}`;
          const type = isDictionary ? `${options?.type ?? 'classic'}` : 'classic';
          const credentials = isDictionary ? `${options?.credentials ?? 'same-origin'}` : 'same-origin';
          if (type !== 'classic' && type !== 'module') throw new TypeError(`'${type}' is not a type of worker`);
          if (!['same-origin', 'omit', 'include'].includes(credentials)) throw new TypeError(`'${credentials}' is not a valid value for 'credentials'`);
          const parts = native.url(to);
          const protocol = parts[1];
          if (protocol !== 'data:' && (parts[10] === 'null' || parts[10] !== ownOrigin)) {
            throw new DOMException(`the script at '${to}' has another origin`, 'SecurityError');
          }
          super();
          const { port1, port2 } = new MessageChannel();
          this.#port = port1;
          const id = ++lastShared;
          sharedOnes.set(id, this);
          // One that another document has made is known if the worker runs.
          const blob = protocol === 'blob:' ? objectUrls.get(beforeHash(to)) : undefined;
          try {
            if (protocol === 'data:') throw new DOMException('shared workers of data: URLs are not supported', 'NotSupportedError');
            outgoing(undefined, each([port2]), (...packed) => rare(6).service('shared-connect', id, [to, name, type, credentials],
              blob ? internals.blobBytes(blob) : null, ...each(packed)));
          } catch (e) {
            later(() => sharedNote('shared-error', id, [`${e?.message}`]));
          }
        }
        get port() { return this.#port; }
      }
      defineHandlers([SharedWorker.prototype], ['error']);
      tag(SharedWorker);
      return SharedWorker;
    };

    const sharedOnes = new Map();
    let lastShared = 0;
    // What the host says about shared workers, and what it says to one.
    const sharedNote = (what, id, texts, body, value, ids) => {
      switch (what) {
        case 'shared-error': {
          const worker = sharedOnes.get(id);
          sharedOnes.delete(id);
          const { 0: message } = texts;
          native.log(3, `the shared worker does not run: ${message}`);
          if (worker) dispatch(worker, new (the('ErrorEvent'))('error', { cancelable: true, message }), true);
          return;
        }
        // It runs, so there is nothing more to tell of.
        case 'shared-ran': return void sharedOnes.delete(id);
        case 'ran': return void rare(6).service('ran', id, [], null);
        case 'connect': {
          const ports = Object.freeze([...each(incoming(value, ids).ports)]);
          dispatch(window, new (the('MessageEvent'))('connect', { data: '', ports, source: ports[0] }), true);
        }
      }
    };

    // New ports for native ones that have arrived.
    const portsOf = (ids) => listMap(ids, (n) => {
      const end = newPipe(null, n);
      remote.set(n, end);
      return new MessagePort(only, end);
    });
    const incoming = (value, ids) => {
      const ports = portsOf(ids);
      return { data: unpack(value, ports), ports };
    };
    // Something came from another thread or page, see `messages::Event`.
    const receive = (event, id, ...args) => {
      const pipe = remote.get(id);
      switch (event) {
        case 0: {
          if (pipe === undefined) {
            for (const n of each(args[1])) rare(6).closePort(n);
            return;
          }
          const ports = portsOf(args[1]);
          const message = { data: unpack(args[0], ports), ports };
          // It may have been transferred within the runtime meanwhile.
          if (pipe.started) tell(pipe, message);
          else listPush(pipe.queue, message);
          return;
        }
        case 1:
          if (pipe && pipe.hear === null) dispatch(pipe.target, new (the('MessageEvent'))('messageerror'), true);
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
          const { 0: message, 1: filename, 2: lineno, 3: colno } = args;
          return worker !== undefined && !dispatch(worker, new (the('ErrorEvent'))('error', { cancelable: true, message, filename, lineno, colno }), true);
        }
        case 6: {
          const posted = rare(6).posted();
          if (posted === undefined) return;
          if (posted === false) return dispatch(window, new (the('MessageEvent'))('messageerror'), true);
          const { 0: value, 1: ids, 2: origin, 3: source } = posted;
          const ports = portsOf(ids);
          fireMessage(window, { data: unpack(value, ports), ports }, { origin, source: source === null ? null : viewOf(source) });
          return;
        }
        case 10: return internals.lockAnswered?.(id, args[0], args[1]);
        case 11: return internals.audioNews?.(id, args[0], args[1], args[2]);
        case 12: return internals.callNews?.(id, args[0], args[1], args[2], args[3]);
        case 13: return internals.trackNews?.(id, args[0], args[1], args[2]);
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
      + 'PromiseRejectionEvent AbortSignal AbortController URL URLSearchParams URLPattern TextEncoder TextDecoder '
      + 'TextEncoderStream TextDecoderStream CompressionStream DecompressionStream ReadableStream ReadableStreamDefaultReader ReadableStreamBYOBReader '
      + 'ReadableStreamDefaultController ReadableByteStreamController ReadableStreamBYOBRequest WritableStream WritableStreamDefaultWriter '
      + 'WritableStreamDefaultController TransformStreamDefaultController '
      + 'TransformStream ByteLengthQueuingStrategy CountQueuingStrategy Headers Request Response fetch Blob File '
      + 'FileReader FormData Crypto crypto structuredClone atob btoa setTimeout clearTimeout setInterval '
      + 'clearInterval queueMicrotask SubtleCrypto CryptoKey Performance PerformanceEntry PerformanceMark PerformanceMeasure '
      + 'PerformanceObserver ReportingObserver performance console MessageChannel MessagePort BroadcastChannel XMLHttpRequest '
      + 'XMLHttpRequestEventTarget XMLHttpRequestUpload WebSocket EventSource ImageData DOMRect DOMRectReadOnly '
      + 'DOMPoint DOMPointReadOnly DOMMatrix DOMMatrixReadOnly DOMQuad reportError origin isSecureContext '
      + 'crossOriginIsolated event onerror onmessage onmessageerror onunhandledrejection onrejectionhandled '
      + 'onlanguagechange onoffline ononline indexedDB IDBFactory IDBRequest IDBOpenDBRequest IDBDatabase '
      + 'IDBTransaction IDBObjectStore IDBIndex IDBCursor IDBCursorWithValue IDBKeyRange IDBRecord '
      + 'IDBVersionChangeEvent DOMStringList Observable Subscriber '
      + 'Scheduler scheduler TaskController TaskSignal TaskPriorityChangeEvent TrustedHTML TrustedScript TrustedScriptURL '
      + 'TrustedTypePolicy TrustedTypePolicyFactory trustedTypes Cache CacheStorage caches LockManager Lock StorageManager '
      + 'FileSystemHandle FileSystemFileHandle FileSystemDirectoryHandle FileSystemWritableFileStream '
      + 'OffscreenCanvas OffscreenCanvasRenderingContext2D CanvasGradient CanvasPattern Path2D TextMetrics ImageBitmap '
      + 'ImageBitmapRenderingContext createImageBitmap WebGLRenderingContext WebGL2RenderingContext WebGLObject WebGLBuffer '
      + 'WebGLTexture WebGLRenderbuffer WebGLFramebuffer WebGLShader WebGLProgram WebGLVertexArrayObject WebGLSampler WebGLQuery '
      + 'WebGLSync WebGLTransformFeedback WebGLUniformLocation WebGLActiveInfo WebGLShaderPrecisionFormat WebGLContextEvent';
    const enterWorker = (port, name) => {
      const audio = typeof name === 'number';
      const names = audio ? 'WebAssembly console DOMException MessagePort MessageEvent Event EventTarget ErrorEvent' : workerNames;
      const keep = new Set(each(names.split(' ')));
      if (!audio && services !== 2 && services !== 3 && takesSources) {
        for (const key of each(['MediaSource', 'MediaSourceHandle', 'SourceBuffer', 'SourceBufferList', 'TimeRanges', 'MediaCapabilities'])) keep.add(key);
      }
      for (const key of each(languageNames)) keep.add(key);
      if (!audio && hasAgentData()) keep.add('NavigatorUAData');
      if (services === 2) for (const key of each(innerServiceNames.split(' '))) keep.add(key);
      for (const key of each(ownKeys(window))) if (typeof key !== 'string' || !keep.has(key)) Reflect.deleteProperty(window, key);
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
      if (audio) {
        const pipe = newPipe(null, port);
        remote.set(port, pipe);
        pipe.started = true;
        pipe.hear = enterAudioWorklet(make, name, (data) => post(pipe, data));
        return;
      }
      lazy('FileReaderSync', () => (the('FileReader'), values.FileReaderSync));
      if (services !== 2 && services !== 3) {
        internals.dedicated = true;
        lazy('FileSystemSyncAccessHandle', () => (the('FileSystemHandle'), values.FileSystemSyncAccessHandle));
      }
      const pageNavigator = the('navigator');
      const members = {};
      for (const key of each(['userAgent', 'appVersion', 'appName', 'appCodeName', 'product', 'platform', 'language',
        'languages', 'onLine', 'hardwareConcurrency', 'locks', 'storage'])) {
        defineProperty(members, key, { get: () => pageNavigator[key], enumerable: true, configurable: true });
      }
      if (internals.dedicated && takesSources) {
        defineProperty(members, 'mediaCapabilities', { get() { the('MediaCapabilities'); return values.mediaCapabilities; }, enumerable: true });
      }
      if (hasAgentData()) defineProperty(members, 'userAgentData', { get: () => pageNavigator.userAgentData, enumerable: true, configurable: true });
      const navigator = create(make('WorkerNavigator', members));
      const place = { toString() { return href; } };
      for (const key of each(URL_PARTS)) {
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
          if (rare(6).isModule()) throw new TypeError('a module worker has no importScripts()');
          for (let i = 0; i < urls.length; i++) {
            const url = `${typed('TrustedScriptURL', urls[i], 'WorkerGlobalScope importScripts')}`;
            urls[i] = native.resolve(url);
            if (urls[i] === null) throw new DOMException(`'${url}' is not a valid URL`, 'SyntaxError');
          }
          for (let i = 0; i < urls.length; i++) {
            const url = urls[i];
            const blob = objectUrls.get(beforeHash(url));
            rare(6).import(url, blob && native.decode(internals.blobBytes(blob), 0, false));
          }
        },
      }, EventTarget.prototype));
      if (services === 2) return enterService(make, scope, name);
      if (services === 3) {
        // It is spoken to through the ports of `connect` only.
        for (const key of each(['onmessage', 'onmessageerror'])) delete window[key];
        setPrototypeOf(window, make('SharedWorkerGlobalScope', setPrototypeOf({ close() { rare(6).close(); } }, scope)));
        defineHandlers([window], ['connect']);
        return void expose('name', name);
      }
      // Frames as the display has them, or, while one is on its way to an element, when it was shown.
      const FRAME = 1000 / 60;
      let frames = new Map();
      let lastFrame = 0;
      let isDue = false;
      const runFrame = (list, id, time) => {
        const f = list.get(id);
        list.delete(id);
        f?.(time);
      };
      const running = [];
      const tick = () => {
        if (canvasParts?.isBusy(tick)) return;
        isDue = false;
        const list = frames;
        frames = new Map();
        running[0] = list;
        const time = native.now();
        for (const { 0: id } of each([...each(list)])) native.task(() => runFrame(list, id, time));
      };
      const pictures = !drawsCanvas ? {} : {
        requestAnimationFrame(callback) {
          frames.set(++lastFrame, callbackArg(callback));
          if (!isDue) inTime(tick, FRAME - native.now() % FRAME);
          isDue = true;
          return lastFrame;
        },
        cancelAnimationFrame(id) {
          id = Number(id);
          frames.delete(id);
          running[0]?.delete(id);
        },
      };
      setPrototypeOf(window, make('DedicatedWorkerGlobalScope', setPrototypeOf({
        ...pictures,
        postMessage(data, options) {
          if (arguments.length === 0) throw new TypeError('1 argument required, but only 0 present');
          post(pipe, data, options);
        },
        close() { rare(6).close(); },
      }, scope)));
      expose('name', name);
    };
    return {
      structuredClone, MessagePort, MessageChannel, makeBroadcastChannel, makeWorker, makeSharedWorker,
      clone, pack, unpack, postTo, transferOf, fireMessage, receive, enterWorker, outgoing, incoming, sharedNote, startPipe, closePipe,
      send: (pipe, data, transfer) => post(pipe, data, transfer),
      twoPipes() {
        const { 0: a, 1: b } = [newPipe(null), newPipe(null)];
        a.other = b;
        b.other = a;
        return [a, b];
      },
    };
  };
  let workParts;
  const work = () => workParts ??= makeWork();
  lazy('structuredClone MessagePort MessageChannel', (name) => work()[name]);
  lazy('BroadcastChannel Worker SharedWorker', (name) => work()[`make${name}`]());

  // ----- Observable -----

  section('Observable Subscriber', () => {
    const AbortController = the('AbortController');
    const AbortSignal = the('AbortSignal');
    const callable = (f, what) => {
      if (typeof f !== 'function') throw new TypeError(`${what} is not a function`);
      return forLater(f);
    };
    const report = (e) => native.report(e);
    const quietly = (f, ...args) => {
      try {
        f(...each(args));
      } catch (e) {
        report(e);
      }
    };
    // Observers here are objects with functions that do not throw.
    let start;
    class Subscriber {
      #observers = []; #active = true; #abort = new AbortController(); #teardowns = [];
      constructor(key) { guard(key); }
      get active() { return this.#active; }
      get signal() { return this.#abort.signal; }
      next(value) {
        if (arguments.length === 0) throw new TypeError('1 argument required, but only 0 present');
        if (this.#active) for (const o of each([...each(this.#observers)])) o.next(value);
      }
      error(error) {
        if (arguments.length === 0) throw new TypeError('1 argument required, but only 0 present');
        if (!this.#active) return report(error);
        const observers = [...each(this.#observers)];
        this.#close(error);
        for (const o of each(observers)) o.error(error);
      }
      complete() {
        if (!this.#active) return;
        const observers = [...each(this.#observers)];
        this.#close();
        for (const o of each(observers)) o.complete();
      }
      addTeardown(teardown) {
        teardown = callable(teardown, 'the teardown');
        if (this.#active) listPush(this.#teardowns, teardown);
        else quietly(teardown);
      }
      #close(...reason) {
        if (!this.#active) return;
        this.#active = false;
        this.#abort.abort(...each(reason));
        while (this.#teardowns.length > 0) quietly(listPop(this.#teardowns));
      }
      #add(observer, signal) {
        listPush(this.#observers, observer);
        if (!signal) return;
        // The last observer to leave ends the subscription.
        const leave = () => {
          const i = listIndexOf(this.#observers, observer);
          if (i >= 0) listSplice(this.#observers, i, 1);
          if (this.#observers.length === 0) this.#close(signal.reason);
        };
        if (signal.aborted) leave();
        else signal.addEventListener('abort', leave, { signal: this.#abort.signal });
      }
      static {
        start = (running, observer, signal, run) => {
          if (running?.active) {
            if (!signal?.aborted) running.#add(observer, signal);
            return running;
          }
          const subscriber = new Subscriber(only);
          subscriber.#add(observer, signal);
          run(subscriber);
          return subscriber;
        };
      }
    }
    tag(Subscriber);

    const pass = (subscriber, next) => ({
      next,
      error: (e) => subscriber.error(e),
      complete: () => subscriber.complete(),
    });
    // `f(...args)`, whose exception ends the subscription. The result is in an
    // array, to tell it apart from having failed.
    const attempt = (subscriber, f, ...args) => {
      try {
        return [f(...each(args))];
      } catch (e) {
        subscriber.error(e);
        return null;
      }
    };
    const signalOf = (options) => {
      const signal = options?.signal;
      if (signal !== undefined && !(signal instanceof AbortSignal)) throw new TypeError('the signal is not an AbortSignal');
      return signal;
    };
    const count = (n) => {
      // As an unsigned number of 64 bits: a negative one is very large.
      n = Math.trunc(Number(n)) || 0;
      return n < 0 ? Infinity : n;
    };

    class Observable {
      #callback; #running = null;
      constructor(callback) { this.#callback = callable(callback, 'the callback'); }

      #run(observer, signal) {
        start(this.#running?.deref(), observer, signal, (subscriber) => {
          this.#running = new WeakRef(subscriber);
          attempt(subscriber, this.#callback, subscriber);
        });
      }
      subscribe(observer = undefined, options = undefined) {
        const own = { next() {}, error: report, complete() {} };
        if (typeof observer === 'function') {
          const next = callable(observer);
          own.next = (v) => quietly(next, v);
        }
        else if (observer !== undefined && observer !== null) {
          if (typeof observer !== 'object') throw new TypeError('the observer is neither a function nor an object');
          for (const name of each(['complete', 'error', 'next'])) {
            if (observer[name] === undefined) continue;
            const f = callable(observer[name], name);
            own[name] = (...args) => quietly(() => apply(f, observer, args));
          }
        }
        this.#run(own, signalOf(options));
      }

      static from(value) {
        if (value instanceof Observable) return value;
        if (value === null || (typeof value !== 'object' && typeof value !== 'function')) {
          throw new TypeError('the value cannot be made an Observable');
        }
        for (const { 0: symbol, 1: isAsync } of each([[Symbol.asyncIterator, true], [Symbol.iterator, false]])) {
          const method = value[symbol];
          if (method === undefined || method === null) continue;
          const iterate = callable(method, 'the method for the iterator');
          return new Observable((subscriber) => {
            const { signal } = subscriber;
            if (signal.aborted) return;
            const iterator = apply(iterate, value, []);
            if (iterator === null || typeof iterator !== 'object') throw new TypeError('the iterator is not an object');
            const { next } = iterator;
            let ended = false;
            signal.addEventListener('abort', () => {
              if (ended) return;
              ended = true;
              const done = iterator.return?.();
              if (isAsync) whenSettled(Promise.resolve(done), undefined, report);
            });
            const step = (result) => {
              if (result === null || typeof result !== 'object') throw new TypeError('the result of the iterator is not an object');
              if (result.done) {
                ended = true;
                subscriber.complete();
                return false;
              }
              subscriber.next(result.value);
              return !signal.aborted;
            };
            // An iterator that throws is not asked to return.
            const failed = (e) => { ended = true; subscriber.error(e); };
            if (!isAsync) {
              try {
                while (step(apply(next, iterator, [])));
              } catch (e) {
                failed(e);
              }
              return;
            }
            const go = () => {
              let result;
              try {
                result = Promise.resolve(apply(next, iterator, []));
              } catch (e) {
                return failed(e);
              }
              whenSettled(whenSettled(result, (r) => { if (!signal.aborted && step(r)) go(); }), undefined, (e) => { if (!signal.aborted) failed(e); });
            };
            go();
          });
        }
        if (value instanceof Promise) {
          return new Observable((subscriber) => {
            whenSettled(value, (v) => {
              subscriber.next(v);
              subscriber.complete();
            }, (e) => subscriber.error(e));
          });
        }
        throw new TypeError('the value cannot be made an Observable');
      }

      takeUntil(value) {
        const notifier = Observable.from(value);
        return new Observable((subscriber) => {
          const stop = () => subscriber.complete();
          notifier.#run({ next: stop, error: stop, complete() {} }, subscriber.signal);
          if (subscriber.active) this.#run(pass(subscriber, (v) => subscriber.next(v)), subscriber.signal);
        });
      }
      map(mapper) {
        mapper = callable(mapper, 'the mapper');
        return new Observable((subscriber) => {
          let i = 0;
          this.#run(pass(subscriber, (v) => {
            const made = attempt(subscriber, mapper, v, i++);
            if (made) subscriber.next(made[0]);
          }), subscriber.signal);
        });
      }
      filter(predicate) {
        predicate = callable(predicate, 'the predicate');
        return new Observable((subscriber) => {
          let i = 0;
          this.#run(pass(subscriber, (v) => {
            if (attempt(subscriber, predicate, v, i++)?.[0]) subscriber.next(v);
          }), subscriber.signal);
        });
      }
      take(amount) {
        const most = count(amount);
        return new Observable((subscriber) => {
          let left = most;
          if (left === 0) return subscriber.complete();
          this.#run(pass(subscriber, (v) => {
            subscriber.next(v);
            if (--left === 0) subscriber.complete();
          }), subscriber.signal);
        });
      }
      drop(amount) {
        const least = count(amount);
        return new Observable((subscriber) => {
          let left = least;
          this.#run(pass(subscriber, (v) => { if (left > 0) left--; else subscriber.next(v); }), subscriber.signal);
        });
      }
      flatMap(mapper) {
        mapper = callable(mapper, 'the mapper');
        return new Observable((subscriber) => {
          const queue = [];
          let i = 0;
          // The run in which the next one is asked for, or -1 while it lasts.
          let busy = 0;
          let done = false;
          const isBusy = () => busy === -1 || busy === run();
          const work = (v) => {
            busy = run();
            const inner = attempt(subscriber, () => Observable.from(mapper(v, i++)));
            inner?.[0].#run({
              ...pass(subscriber, (x) => subscriber.next(x)),
              complete() {
                if (queue.length > 0) return work(listShift(queue));
                busy = 0;
                if (done) subscriber.complete();
              },
            }, subscriber.signal);
            if (busy !== 0) busy = -1;
          };
          this.#run({
            ...pass(subscriber, (v) => { if (isBusy()) listPush(queue, v); else work(v); }),
            complete() {
              done = true;
              if (!isBusy()) subscriber.complete();
            },
          }, subscriber.signal);
        });
      }
      switchMap(mapper) {
        mapper = callable(mapper, 'the mapper');
        return new Observable((subscriber) => {
          let i = 0;
          let done = false;
          let active = null;
          this.#run({
            ...pass(subscriber, (v) => {
              active?.abort();
              const own = active = new AbortController();
              const inner = attempt(subscriber, () => Observable.from(mapper(v, i++)));
              inner?.[0].#run({
                ...pass(subscriber, (x) => subscriber.next(x)),
                complete() {
                  if (active === own) active = null;
                  if (done && active === null) subscriber.complete();
                },
              }, internals.anySignal(each([own.signal, subscriber.signal])));
            }),
            complete() {
              done = true;
              if (active === null) subscriber.complete();
            },
          }, subscriber.signal);
        });
      }
      inspect(inspector = undefined) {
        const own = typeof inspector === 'function' ? { next: inspector } : inspector ?? {};
        const { 0: subscribe, 1: abort, 2: next, 3: error, 4: complete } = listMap(['subscribe', 'abort', 'next', 'error', 'complete'], (name) => own[name] === undefined ? undefined : callable(own[name], name));
        return new Observable((subscriber) => {
          const { signal } = subscriber;
          // Only if it is the consumer that ends it.
          const aborted = () => quietly(abort, signal.reason);
          if (subscribe) {
            try {
              subscribe();
            } catch (e) {
              return subscriber.error(e);
            }
          }
          if (abort) signal.addEventListener('abort', aborted);
          const quiet = () => { if (abort) signal.removeEventListener('abort', aborted); };
          const tell = (f, ...args) => {
            if (!f) return true;
            try {
              f(...each(args));
              return true;
            } catch (e) {
              quiet();
              subscriber.error(e);
              return false;
            }
          };
          this.#run({
            next(v) { if (tell(next, v)) subscriber.next(v); },
            error(e) { quiet(); if (tell(error, e)) subscriber.error(e); },
            complete() { quiet(); if (tell(complete)) subscriber.complete(); },
          }, signal);
        });
      }
      catch(callback) {
        callback = callable(callback, 'the callback');
        return new Observable((subscriber) => {
          this.#run({
            ...pass(subscriber, (v) => subscriber.next(v)),
            error(e) {
              const inner = attempt(subscriber, () => Observable.from(callback(e)));
              inner?.[0].#run(pass(subscriber, (v) => subscriber.next(v)), subscriber.signal);
            },
          }, subscriber.signal);
        });
      }
      finally(callback) {
        callback = callable(callback, 'the callback');
        return new Observable((subscriber) => {
          subscriber.addTeardown(callback);
          this.#run(pass(subscriber, (v) => subscriber.next(v)), subscriber.signal);
        });
      }

      // A promise for what an observer finds: `make(resolve, reject)` returns
      // the observer. Settling it ends the subscription.
      #promise(options, make) {
        return new Promise((resolve, reject) => {
          const outer = signalOf(options);
          const own = new AbortController();
          if (outer?.aborted) return reject(outer.reason);
          outer?.addEventListener('abort', () => { reject(outer.reason); own.abort(outer.reason); }, { signal: own.signal });
          const stop = (settle) => (v) => { settle(v); own.abort(v); };
          this.#run({ error: reject, ...make(resolve, reject, stop(resolve), stop(reject)) }, own.signal);
        });
      }
      async toArray(options = undefined) {
        const all = [];
        return this.#promise(options, (resolve) => ({ next: (v) => listPush(all, v), complete: () => resolve(all) }));
      }
      async forEach(callback, options = undefined) {
        callback = callable(callback, 'the callback');
        let i = 0;
        return this.#promise(options, (resolve, reject, found, failed) => ({
          next(v) {
            try {
              callback(v, i++);
            } catch (e) {
              failed(e);
            }
          },
          complete: () => resolve(),
        }));
      }
      // `test` says of each result of the callback whether it settles all.
      #search(callback, options, test, last) {
        callback = callable(callback, 'the callback');
        let i = 0;
        return this.#promise(options, (resolve, reject, found, failed) => ({
          next(v) {
            let result;
            try {
              result = test(callback(v, i++), v);
            } catch (e) {
              return failed(e);
            }
            if (result) found(result[0]);
          },
          complete: () => resolve(last),
        }));
      }
      async every(predicate, options = undefined) { return this.#search(predicate, options, (r) => (r ? null : [false]), true); }
      async some(predicate, options = undefined) { return this.#search(predicate, options, (r) => (r ? [true] : null), false); }
      async find(predicate, options = undefined) { return this.#search(predicate, options, (r, v) => (r ? [v] : null), undefined); }
      async first(options = undefined) {
        return this.#promise(options, (resolve, reject, found) => ({
          next: found, complete: () => reject(new RangeError('there are no values')),
        }));
      }
      async last(options = undefined) {
        let last;
        return this.#promise(options, (resolve, reject) => ({
          next(v) { last = [v]; },
          complete: () => (last ? resolve(last[0]) : reject(new RangeError('there are no values'))),
        }));
      }
      async reduce(reducer, ...rest) {
        reducer = callable(reducer, 'the reducer');
        let sum = rest.length > 0 ? [rest[0]] : null;
        let i = 0;
        return this.#promise(rest[1], (resolve, reject, found, failed) => ({
          next(v) {
            if (sum === null) {
              sum = [v];
              i++;
              return;
            }
            try {
              sum = [reducer(sum[0], v, i++)];
            } catch (e) {
              failed(e);
            }
          },
          complete: () => (sum ? resolve(sum[0]) : reject(new TypeError('there are no values and no first one'))),
        }));
      }
    }
    tag(Observable);
    return { Observable, Subscriber };
  });
  define(EventTarget.prototype, {
    when(type, options = undefined) {
      const { capture = false, passive } = options ?? {};
      type = `${type}`;
      const target = this ?? window;
      return new (the('Observable'))((subscriber) => {
        target.addEventListener(type, (event) => subscriber.next(event), { capture, passive, signal: subscriber.signal });
      });
    },
  });
