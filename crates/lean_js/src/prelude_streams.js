  // ===== prelude_streams.js: streams =====

  // The three kinds of streams and their queues, by the rules of the Streams
  // Standard. What a stream is made of is in plain objects that a page does not
  // see; its classes only look after the arguments. Made when a page or a body
  // needs one.
  section('ReadableStream ReadableStreamDefaultReader ReadableStreamBYOBReader ReadableStreamDefaultController '
    + 'ReadableByteStreamController ReadableStreamBYOBRequest WritableStream WritableStreamDefaultWriter '
    + 'WritableStreamDefaultController TransformStream TransformStreamDefaultController ByteLengthQueuingStrategy '
    + 'CountQueuingStrategy', () => {
    // As they are when the first stream is made.
    const { Uint8Array, DataView, ArrayBuffer } = window;
    const { transfer } = ArrayBuffer.prototype;
    const nothing = () => {};
    const wrong = (message) => new TypeError(message);
    const released = () => wrong('the reader or writer has been released');

    // ----- promises -----

    const resolved = Promise.resolve;
    const rejected = (error) => new NativePromise((_, reject) => reject(error));
    const next = whenSettled;
    const hush = (promise) => { whenSettled(promise, undefined, nothing); };
    // One that is settled from outside. `open` as long as it is not.
    const defer = () => {
      const d = { open: true, promise: null, resolve: null, reject: null };
      d.promise = new NativePromise((resolve, reject) => { d.resolve = resolve; d.reject = reject; });
      return d;
    };
    const fulfil = (d, value) => {
      d.open = false;
      d.resolve(instead(value));
    };
    const refuse = (d, error) => {
      d.open = false;
      d.reject(error);
      hush(d.promise);
    };
    const done = (value) => {
      const d = defer();
      fulfil(d, value);
      return d;
    };
    const failed = (error) => {
      const d = defer();
      refuse(d, error);
      return d;
    };
    // A method of the page, whose answer is a promise. It is called in the name
    // of the document that makes the stream.
    const calling = (object, given) => {
      if (given === undefined) return () => resolved(undefined);
      const f = typeof given === 'function' ? forLater(given) : given;
      return (...args) => calls(object, f, args);
    };
    const calls = (object, f, args) => {
      try {
        // A promise that the page gives is not taken itself, but waited for.
        const value = apply(f, object, args);
        return new NativePromise((resolve) => resolve(instead(value)));
      } catch (e) {
        return rejected(e);
      }
    };

    // ----- arguments -----

    const isObject = (v) => (typeof v === 'object' && v !== null) || typeof v === 'function';
    const dictionary = (v, what = 'the options') => {
      if (v === undefined || v === null) return {};
      if (!isObject(v)) throw wrong(`${what} have to be an object`);
      return v;
    };
    const callback = (object, name) => {
      const f = object[name];
      if (f !== undefined && typeof f !== 'function') throw wrong(`'${name}' is not a function`);
      return f;
    };
    const strategyOf = (value) => {
      const from = dictionary(value, 'a strategy');
      let { highWaterMark } = from;
      if (highWaterMark !== undefined) highWaterMark = +highWaterMark;
      return { highWaterMark, size: callback(from, 'size') };
    };
    const markOf = ({ highWaterMark }, usual) => {
      if (highWaterMark === undefined) return usual;
      if (!(highWaterMark >= 0)) throw new RangeError('the high water mark must not be negative');
      return highWaterMark;
    };
    const sizeOf = ({ size }) => {
      if (size === undefined) return () => 1;
      size = forLater(size);
      return (chunk) => +apply(size, undefined, [chunk]);
    };

    // ----- queues -----

    // Those of controllers: chunks and sizes. What is taken from the front
    // leaves a gap that goes from time to time.
    const newQueue = () => ({ items: [], head: 0, size: 0 });
    const isEmpty = (q) => q.head === q.items.length;
    const enqueue = (q, value, size) => {
      if (!(size >= 0) || size === Infinity) throw new RangeError('the size of a chunk has to be a number that is not negative');
      listAdd(q.items, value, size);
      q.size += size;
    };
    const dequeue = (q) => {
      const { items, head } = q;
      const value = items[head];
      q.size = Math.max(q.size - items[head + 1], 0);
      items[head] = undefined;
      q.head += 2;
      if (q.head === items.length) {
        q.items = [];
        q.head = 0;
      } else if (q.head > 500 && q.head * 2 > items.length) {
        q.items = listSlice(items, q.head);
        q.head = 0;
      }
      return value;
    };

    // ----- readable streams -----

    // The state behind each object.
    let readable;
    let controllerOf;
    let requestOf;
    const isLocked = (r) => r.reader !== null;
    const settleClosed = (r) => {
      r.state = 'closed';
      const { reader } = r;
      if (reader === null) return;
      fulfil(reader.closed);
      if (!reader.bytes) for (const q of each(listSplice(reader.requests, 0))) q.close();
    };
    const settleError = (r, e) => {
      r.state = 'errored';
      r.error = e;
      const { reader } = r;
      if (reader === null) return;
      refuse(reader.closed, e);
      for (const q of each(listSplice(reader.requests, 0))) q.error(e);
    };
    const cancelStream = (r, reason) => {
      r.disturbed = true;
      if (r.state === 'closed') return resolved(undefined);
      if (r.state === 'errored') return rejected(r.error);
      settleClosed(r);
      if (r.reader !== null && r.reader.bytes) for (const q of each(listSplice(r.reader.requests, 0))) q.close(undefined);
      return next(r.controller.cancelSteps(reason), nothing);
    };
    const newReader = (r, bytes) => {
      if (isLocked(r)) throw wrong('the stream is locked');
      if (bytes && !r.controller.isBytes) throw wrong('this is not a stream of bytes');
      return (r.reader = {
        stream: r, bytes, requests: [], closed: r.state === 'readable' ? defer() : r.state === 'closed' ? done() : failed(r.error),
      });
    };
    const release = (reader) => {
      const r = reader.stream;
      const e = released();
      if (reader.closed.open) refuse(reader.closed, e);
      else reader.closed = failed(e);
      r.controller.releaseSteps();
      r.reader = reader.stream = null;
      for (const q of each(listSplice(reader.requests, 0))) q.error(e);
    };
    const read = (reader, request) => {
      const r = reader.stream;
      r.disturbed = true;
      if (r.state === 'closed') request.close();
      else if (r.state === 'errored') request.error(r.error);
      else r.controller.pullSteps(request);
    };
    const waitingReads = (r) => (r.reader !== null && !r.reader.bytes ? r.reader.requests.length : 0);
    const waitingViews = (r) => (r.reader !== null && r.reader.bytes ? r.reader.requests.length : 0);
    // A request of script: its promise has what arrives.
    const answering = (d) => ({
      chunk: (value) => fulfil(d, { value, done: false }),
      close: (value) => fulfil(d, { value, done: true }),
      error: (e) => { d.reject(e); },
    });

    // What both controllers do. `c.pull` and `c.cancel` are the methods of the
    // source.
    const callPull = (c) => {
      if (!c.wants()) return;
      if (c.pulling) {
        c.again = true;
        return;
      }
      c.pulling = true;
      next(c.pull(), () => {
        c.pulling = false;
        if (!c.again) return;
        c.again = false;
        callPull(c);
      }, (e) => c.fail(e));
    };
    const forget = (c) => { c.pull = c.cancel = c.size = undefined; };
    const start = (c, begin) => {
      next(resolved(begin()), () => {
        c.started = true;
        callPull(c);
      }, (e) => c.fail(e));
    };
    const desired = (c) => (c.stream.state === 'errored' ? null : c.stream.state === 'closed' ? 0 : c.mark - c.queue.size);
    const isOpen = (c) => !c.closing && c.stream.state === 'readable';
    const newController = (stream, isBytes, pull, cancel, mark) => (stream.controller = {
      stream, isBytes, pull, cancel, mark, size: undefined, queue: newQueue(), started: false, closing: false, pulling: false, again: false, self: null,
    });

    const makeDefault = (stream, begin, pull, cancel, mark, size, wrap) => {
      const c = newController(stream, false, pull, cancel, mark);
      c.size = size;
      c.wants = () => isOpen(c) && c.started && (waitingReads(stream) > 0 || desired(c) > 0);
      c.fail = (e) => {
        if (stream.state !== 'readable') return;
        c.queue = newQueue();
        forget(c);
        settleError(stream, e);
      };
      c.cancelSteps = (reason) => {
        c.queue = newQueue();
        const result = c.cancel(reason);
        forget(c);
        return result;
      };
      c.pullSteps = (request) => {
        if (isEmpty(c.queue)) {
          listPush(stream.reader.requests, request);
          return callPull(c);
        }
        const chunk = dequeue(c.queue);
        if (c.closing && isEmpty(c.queue)) {
          forget(c);
          settleClosed(stream);
        } else callPull(c);
        request.chunk(chunk);
      };
      c.releaseSteps = nothing;
      if (wrap) c.self = new ReadableStreamDefaultController(only, c);
      start(c, () => begin(c.self));
      return c;
    };
    const closeDefault = (c) => {
      if (!isOpen(c)) return;
      c.closing = true;
      if (!isEmpty(c.queue)) return;
      forget(c);
      settleClosed(c.stream);
    };
    const enqueueDefault = (c, chunk) => {
      if (!isOpen(c)) return;
      if (waitingReads(c.stream) > 0) listShift(c.stream.reader.requests).chunk(chunk);
      else {
        try {
          const size = c.size(chunk);
          enqueue(c.queue, chunk, size);
        } catch (e) {
          c.fail(e);
          throw e;
        }
      }
      callPull(c);
    };

    // ----- streams of bytes -----

    // A buffer that is taken away from the page.
    const taken = (buffer) => apply(transfer, buffer, []);
    // A view to be filled, and what it was made with. `least` bytes are asked for.
    const viewOf = (p) => new p.type(taken(p.buffer), p.offset, p.filled / p.unit);
    const dropRequest = (c) => {
      if (c.request === null) return;
      c.request.controller = c.request.view = null;
      c.request = null;
    };
    const queueBytes = (c, buffer, offset, length) => enqueue(c.queue, { buffer, offset, length }, length);
    const queueCopy = (c, buffer, offset, length) => {
      let copy;
      try {
        copy = buffer.slice(offset, offset + length);
      } catch (e) {
        c.fail(e);
        throw e;
      }
      queueBytes(c, copy, 0, length);
    };
    const deliver = (stream, p) => {
      const over = stream.state === 'closed';
      const view = viewOf(p);
      const request = listShift(stream.reader.requests);
      if (over) request.close(view);
      else request.chunk(view);
    };
    // Whether the view has enough now.
    const fill = (c, p) => {
      const most = p.filled + Math.min(c.queue.size, p.length - p.filled);
      const whole = most - most % p.unit;
      const enough = whole >= p.least;
      let left = (enough ? whole : most) - p.filled;
      while (left > 0) {
        const entry = c.queue.items[c.queue.head];
        const count = Math.min(left, entry.length);
        new Uint8Array(p.buffer).set(new Uint8Array(entry.buffer, entry.offset, count), p.offset + p.filled);
        if (entry.length === count) dequeue(c.queue);
        else {
          entry.offset += count;
          entry.length -= count;
          c.queue.items[c.queue.head + 1] -= count;
          c.queue.size -= count;
        }
        p.filled += count;
        left -= count;
      }
      return enough;
    };
    const fillViews = (c) => {
      const full = [];
      while (c.views.length > 0 && c.queue.size > 0) if (fill(c, c.views[0])) listPush(full, listShift(c.views));
      return full;
    };
    const drained = (c) => {
      if (c.queue.size === 0 && c.closing) {
        forget(c);
        settleClosed(c.stream);
      } else callPull(c);
    };
    const giveFirst = (c, request) => {
      const { buffer, offset, length } = dequeue(c.queue);
      drained(c);
      request.chunk(new Uint8Array(buffer, offset, length));
    };
    const keepOrphan = (c, p) => {
      if (p.filled > 0) queueCopy(c, p.buffer, p.offset, p.filled);
      listShift(c.views);
    };
    const requestFor = (c) => {
      if (c.request === null && c.views.length > 0) {
        const p = c.views[0];
        const q = { controller: c, view: new Uint8Array(p.buffer, p.offset + p.filled, p.length - p.filled), self: null };
        c.request = q;
        q.self = new ReadableStreamBYOBRequest(only, q);
      }
      return c.request;
    };
    const makeBytes = (stream, begin, pull, cancel, mark, automatic) => {
      const c = newController(stream, true, pull, cancel, mark);
      c.views = [];
      c.request = null;
      c.wants = () => isOpen(c) && c.started && (waitingReads(stream) > 0 || waitingViews(stream) > 0 || desired(c) > 0);
      const clear = () => {
        dropRequest(c);
        c.views = [];
        c.queue = newQueue();
      };
      c.fail = (e) => {
        if (stream.state !== 'readable') return;
        clear();
        forget(c);
        settleError(stream, e);
      };
      c.cancelSteps = (reason) => {
        clear();
        const result = c.cancel(reason);
        forget(c);
        return result;
      };
      c.pullSteps = (request) => {
        if (c.queue.size > 0) return giveFirst(c, request);
        if (automatic !== undefined) {
          let buffer;
          try {
            buffer = new ArrayBuffer(automatic);
          } catch (e) {
            return request.error(e);
          }
          listPush(c.views, { buffer, whole: automatic, offset: 0, length: automatic, filled: 0, least: 1, unit: 1, type: Uint8Array, reader: 'default' });
        }
        listPush(stream.reader.requests, request);
        return callPull(c);
      };
      c.releaseSteps = () => {
        if (c.views.length === 0) return;
        c.views.length = 1;
        c.views[0].reader = 'none';
      };
      c.self = new ReadableByteStreamController(only, c);
      start(c, () => begin(c.self));
      return c;
    };
    const closeBytes = (c) => {
      if (!isOpen(c)) return;
      if (c.queue.size > 0) {
        c.closing = true;
        return;
      }
      if (c.views.length > 0 && c.views[0].filled % c.views[0].unit !== 0) {
        const e = wrong('there are not enough bytes for the last element');
        c.fail(e);
        throw e;
      }
      forget(c);
      settleClosed(c.stream);
    };
    const enqueueBytes = (c, chunk) => {
      if (!isOpen(c)) return;
      const { stream } = c;
      const { byteOffset, byteLength } = chunk;
      if (chunk.buffer.detached) throw wrong('the buffer is detached');
      const buffer = taken(chunk.buffer);
      if (c.views.length > 0) {
        const p = c.views[0];
        if (p.buffer.detached) throw wrong('the buffer of the request is detached');
        dropRequest(c);
        p.buffer = taken(p.buffer);
        if (p.reader === 'none') keepOrphan(c, p);
      }
      if (stream.reader !== null && !stream.reader.bytes) {
        while (stream.reader.requests.length > 0 && c.queue.size > 0) giveFirst(c, listShift(stream.reader.requests));
        if (waitingReads(stream) === 0) queueBytes(c, buffer, byteOffset, byteLength);
        else {
          if (c.views.length > 0) listShift(c.views);
          listShift(stream.reader.requests).chunk(new Uint8Array(buffer, byteOffset, byteLength));
        }
      } else {
        queueBytes(c, buffer, byteOffset, byteLength);
        if (stream.reader !== null) for (const p of each(fillViews(c))) deliver(stream, p);
      }
      callPull(c);
    };
    const respondWith = (c, count) => {
      const { stream } = c;
      const p = c.views[0];
      dropRequest(c);
      if (stream.state === 'closed') {
        if (p.reader === 'none') listShift(c.views);
        const full = [];
        while (full.length < waitingViews(stream)) listPush(full, listShift(c.views));
        for (const one of each(full)) deliver(stream, one);
      } else {
        p.filled += count;
        if (p.reader === 'none') {
          keepOrphan(c, p);
          for (const one of each(fillViews(c))) deliver(stream, one);
        } else if (p.filled >= p.least) {
          listShift(c.views);
          const rest = p.filled % p.unit;
          if (rest > 0) {
            queueCopy(c, p.buffer, p.offset + p.filled - rest, rest);
            p.filled -= rest;
          }
          const full = fillViews(c);
          deliver(stream, p);
          for (const one of each(full)) deliver(stream, one);
        }
      }
      callPull(c);
    };
    const checkCount = (c, count) => {
      if (c.stream.state === 'closed' ? count !== 0 : count === 0) throw wrong('that many bytes cannot have been written');
      if (c.views[0].filled + count > c.views[0].length) throw new RangeError('more bytes than there is space');
    };
    const respond = (c, count) => {
      checkCount(c, count);
      c.views[0].buffer = taken(c.views[0].buffer);
      respondWith(c, count);
    };
    const respondView = (c, view) => {
      const p = c.views[0];
      const { byteLength, byteOffset, buffer } = view;
      if (c.stream.state === 'closed' ? byteLength !== 0 : byteLength === 0) throw wrong('that many bytes cannot have been written');
      if (p.offset + p.filled !== byteOffset || p.whole !== buffer.byteLength || p.filled + byteLength > p.length) {
        throw new RangeError('the view is not the one of the request');
      }
      p.buffer = taken(buffer);
      respondWith(c, byteLength);
    };
    const readView = (reader, view, least, request) => {
      const r = reader.stream;
      r.disturbed = true;
      if (r.state === 'errored') return request.error(r.error);
      const c = r.controller;
      const isData = view instanceof DataView;
      const unit = isData ? 1 : view.BYTES_PER_ELEMENT;
      const { byteOffset: offset, byteLength: length } = view;
      const type = isData ? DataView : window[view[Symbol.toStringTag]];
      let buffer;
      try {
        buffer = taken(view.buffer);
      } catch (e) {
        return request.error(e);
      }
      const p = { buffer, whole: buffer.byteLength, offset, length, filled: 0, least: least * unit, unit, type, reader: 'byob' };
      if (c.views.length === 0) {
        if (r.state === 'closed') return request.close(new type(buffer, offset, 0));
        if (c.queue.size > 0) {
          if (fill(c, p)) {
            const full = viewOf(p);
            drained(c);
            return request.chunk(full);
          }
          if (c.closing) {
            const e = wrong('there are not enough bytes for the view');
            c.fail(e);
            return request.error(e);
          }
        }
        listPush(c.views, p);
        listPush(reader.requests, request);
        return callPull(c);
      }
      listPush(c.views, p);
      return void listPush(reader.requests, request);
    };

    // ----- the classes of readable streams -----

    const newState = () => ({ state: 'readable', reader: null, error: undefined, disturbed: false, controller: null });
    // A stream of the prelude, without a source of the page.
    const createReadable = (begin, pull, cancel, mark = 1, size = () => 1) => {
      const stream = new ReadableStream(only, newState());
      makeDefault(readable(stream), begin, pull, cancel, mark, size, false);
      return stream;
    };
    const createBytes = (pull, cancel) => {
      const stream = new ReadableStream(only, newState());
      makeBytes(readable(stream), nothing, pull, cancel, 0, undefined);
      return stream;
    };
    const flag = (options, name) => !!options[name];
    const pipeOptions = (options) => {
      const from = dictionary(options);
      const out = { preventAbort: flag(from, 'preventAbort'), preventCancel: flag(from, 'preventCancel'), preventClose: flag(from, 'preventClose'), signal: from.signal };
      if (out.signal !== undefined && !(out.signal instanceof the('AbortSignal'))) throw wrong("'signal' is not an AbortSignal");
      return out;
    };
    class ReadableStream {
      #r;
      constructor(source, strategy) {
        if (source === only) {
          this.#r = strategy;
          return;
        }
        if (source !== undefined && !isObject(source)) throw wrong('the source has to be an object');
        const plan = strategyOf(strategy);
        const from = source ?? {};
        let { autoAllocateChunkSize: automatic } = from;
        if (automatic !== undefined) {
          automatic = Math.trunc(+automatic);
          if (!(automatic >= 0 && automatic <= Number.MAX_SAFE_INTEGER)) throw wrong("'autoAllocateChunkSize' is out of range");
        }
        const cancel = callback(from, 'cancel');
        const pull = callback(from, 'pull');
        const begin = callback(from, 'start');
        const { type } = from;
        if (type !== undefined && `${type}` !== 'bytes') throw wrong(`'${type}' is not a type of streams`);
        const r = this.#r = newState();
        const starts = (controller) => (begin === undefined ? undefined : apply(begin, source, [controller]));
        let c;
        const pulls = calling(source, pull);
        const cancels = calling(source, cancel);
        if (type !== undefined) {
          if (plan.size !== undefined) throw new RangeError('the chunks of a stream of bytes have their own size');
          const mark = markOf(plan, 0);
          if (automatic === 0) throw wrong("'autoAllocateChunkSize' must not be 0");
          c = makeBytes(r, starts, () => pulls(c.self), cancels, mark, automatic);
        } else {
          const size = sizeOf(plan);
          c = makeDefault(r, starts, () => pulls(c.self), cancels, markOf(plan, 1), size, true);
        }
      }
      static {
        readable = (stream) => stream.#r;
        internals.isReadable = (stream) => typeof stream === 'object' && stream !== null && #r in stream;
        internals.isLocked = (stream) => isLocked(stream.#r);
        internals.isDisturbed = (stream) => stream.#r.disturbed;
        // Reads all there is: `take` gets each piece, and `end` nothing or the
        // error. `take` returns the error if it wants no more.
        internals.drain = (stream, take, end) => {
          const r = stream.#r;
          const reader = newReader(r, false);
          // Pieces that are there already come at once: one after the other,
          // not each inside the one before.
          let more = true;
          let going = false;
          const go = () => {
            if (going) return;
            going = true;
            while (more) {
              more = false;
              read(reader, request);
            }
            going = false;
          };
          const request = {
            chunk(piece) {
              const error = take(piece);
              if (error !== undefined) {
                hush(cancelStream(r, error));
                return end(error);
              }
              more = true;
              go();
            },
            close: () => end(),
            error: (e) => end(e),
          };
          go();
        };
      }
      get locked() { return isLocked(this.#r); }
      cancel(reason = undefined) {
        if (!(internals.isReadable(this))) return rejected(wrong('not a ReadableStream'));
        return isLocked(this.#r) ? rejected(wrong('the stream is locked')) : cancelStream(this.#r, reason);
      }
      getReader(options = undefined) {
        const r = this.#r;
        const { mode } = dictionary(options);
        if (mode === undefined) return new ReadableStreamDefaultReader(this);
        if (`${mode}` !== 'byob') throw wrong(`'${mode}' is not a mode of readers`);
        return r && new ReadableStreamBYOBReader(this);
      }
      pipeThrough(transform, options = undefined) {
        const r = this.#r;
        need(arguments, 1);
        const pair = dictionary(transform, 'the transform stream');
        const from = pair.readable;
        if (!internals.isReadable(from)) throw wrong("'readable' is not a ReadableStream");
        const to = pair.writable;
        if (!isWritable(to)) throw wrong("'writable' is not a WritableStream");
        const plan = pipeOptions(options);
        if (isLocked(r) || writable(to).writer !== null) throw wrong('the stream is locked');
        hush(pipe(r, writable(to), plan));
        return from;
      }
      pipeTo(target, options = undefined) {
        try {
          const r = this.#r;
          need(arguments, 1);
          if (!isWritable(target)) throw wrong("parameter 1 is not of type 'WritableStream'");
          const plan = pipeOptions(options);
          if (isLocked(r) || writable(target).writer !== null) throw wrong('the stream is locked');
          return pipe(r, writable(target), plan);
        } catch (e) {
          return rejected(e);
        }
      }
      tee() { return this.#r.controller.isBytes ? teeBytes(this.#r) : teeDefault(this.#r); }
      values(options = undefined) {
        const r = this.#r;
        const preventCancel = flag(dictionary(options), 'preventCancel');
        const iterator = create(iteratorPrototype);
        iterators.set(iterator, { reader: newReader(r, false), preventCancel, ongoing: null, over: false });
        return iterator;
      }
      static from(items) {
        need(arguments, 1);
        return fromItems(items);
      }
    }
    defineProperty(ReadableStream, 'length', { value: 0 });
    defineProperty(ReadableStream.prototype, Symbol.asyncIterator, { value: ReadableStream.prototype.values, writable: true, configurable: true });

    const closedOf = (it, get) => {
      try {
        return get(it).closed.promise;
      } catch (e) {
        return rejected(e);
      }
    };
    const cancelOf = (it, stateOf, reason) => {
      try {
        const reader = stateOf(it);
        return reader.stream === null ? rejected(released()) : cancelStream(reader.stream, reason);
      } catch (e) {
        return rejected(e);
      }
    };
    // What both kinds of readers have, each by its own way to their state.
    const readerMembers = (stateOf) => ({
      get closed() { return closedOf(this, stateOf); },
      cancel(reason = undefined) { return cancelOf(this, stateOf, reason); },
      releaseLock() {
        const reader = stateOf(this);
        if (reader.stream !== null) release(reader);
      },
    });
    const streamArgument = (args) => {
      need(args, 1);
      if (!internals.isReadable(args[0])) throw wrong("parameter 1 is not of type 'ReadableStream'");
      return readable(args[0]);
    };
    class ReadableStreamDefaultReader {
      #reader;
      constructor(stream) { this.#reader = newReader(streamArgument(arguments), false); }
      static { define(this.prototype, readerMembers((it) => it.#reader)); }
      read() {
        try {
          const reader = this.#reader;
          if (reader.stream === null) throw released();
          const d = defer();
          read(reader, answering(d));
          return d.promise;
        } catch (e) {
          return rejected(e);
        }
      }
    }
    class ReadableStreamBYOBReader {
      #reader;
      constructor(stream) { this.#reader = newReader(streamArgument(arguments), true); }
      static { define(this.prototype, readerMembers((it) => it.#reader)); }
      read(view, options = undefined) {
        try {
          const reader = this.#reader;
          if (!ArrayBuffer.isView(view)) throw wrong("parameter 1 is not of type 'ArrayBufferView'");
          if (!(view.buffer instanceof ArrayBuffer)) throw wrong('the buffer cannot be shared');
          let { min } = dictionary(options);
          if (min === undefined) min = 1;
          else {
            min = Math.trunc(+min);
            if (!(min >= 0 && min <= Number.MAX_SAFE_INTEGER)) throw wrong("'min' is out of range");
          }
          if (view.byteLength === 0 || view.buffer.byteLength === 0) throw wrong('the view has no space');
          if (view.buffer.detached) throw wrong('the buffer is detached');
          if (min === 0) throw wrong("'min' must not be 0");
          if (min > (view.length ?? view.byteLength)) throw new RangeError("'min' is more than the view has space for");
          if (reader.stream === null) throw released();
          const d = defer();
          readView(reader, view, min, answering(d));
          return d.promise;
        } catch (e) {
          return rejected(e);
        }
      }
    }

    class ReadableStreamDefaultController {
      #c;
      constructor(key = undefined, c = undefined) { guard(key); this.#c = c; }
      static { controllerOf = (it) => it.#c; }
      get desiredSize() { return desired(this.#c); }
      close() {
        if (!isOpen(this.#c)) throw wrong('the stream is closed');
        closeDefault(this.#c);
      }
      enqueue(chunk = undefined) {
        if (!isOpen(this.#c)) throw wrong('the stream is closed');
        enqueueDefault(this.#c, chunk);
      }
      error(e = undefined) { this.#c.fail(e); }
    }
    class ReadableByteStreamController {
      #c;
      constructor(key = undefined, c = undefined) { guard(key); this.#c = c; }
      get byobRequest() { return requestFor(this.#c)?.self ?? null; }
      get desiredSize() { return desired(this.#c); }
      close() {
        if (!isOpen(this.#c)) throw wrong('the stream is closed');
        closeBytes(this.#c);
      }
      enqueue(chunk) {
        const c = this.#c;
        need(arguments, 1);
        if (!ArrayBuffer.isView(chunk)) throw wrong("parameter 1 is not of type 'ArrayBufferView'");
        if (!(chunk.buffer instanceof ArrayBuffer)) throw wrong('the buffer cannot be shared');
        if (chunk.byteLength === 0 || chunk.buffer.byteLength === 0) throw wrong('the chunk is empty');
        if (!isOpen(c)) throw wrong('the stream is closed');
        enqueueBytes(c, chunk);
      }
      error(e = undefined) { this.#c.fail(e); }
    }
    class ReadableStreamBYOBRequest {
      #q;
      constructor(key = undefined, q = undefined) { guard(key); this.#q = q; }
      static { requestOf = (it) => it.#q; }
      get view() { return this.#q.view; }
      respond(count) {
        const q = this.#q;
        need(arguments, 1);
        count = Math.trunc(+count);
        if (!(count >= 0 && count <= Number.MAX_SAFE_INTEGER)) throw wrong('the number of bytes is out of range');
        if (q.controller === null) throw wrong('the request is over');
        if (q.view.buffer.detached) throw wrong('the buffer is detached');
        respond(q.controller, count);
      }
      respondWithNewView(view) {
        const q = this.#q;
        need(arguments, 1);
        if (!ArrayBuffer.isView(view)) throw wrong("parameter 1 is not of type 'ArrayBufferView'");
        if (q.controller === null) throw wrong('the request is over');
        if (view.buffer.detached) throw wrong('the buffer is detached');
        respondView(q.controller, view);
      }
    }

    // ----- iteration -----

    const iterators = new WeakMap();
    const iterate = (iterator, steps) => {
      const i = iterators.get(iterator);
      if (i === undefined) return rejected(wrong('not an iterator of a stream'));
      const run = () => steps(i);
      return i.ongoing = next(i.ongoing === null ? run() : next(i.ongoing, run, run));
    };
    const iteratorPrototype = create(getPrototypeOf(getPrototypeOf(async function* () {}.prototype)));
    define(iteratorPrototype, {
      next() {
        return iterate(this, (i) => {
          if (i.over) return resolved({ value: undefined, done: true });
          const d = defer();
          const end = () => {
            i.over = true;
            release(i.reader);
          };
          read(i.reader, {
            chunk: (value) => fulfil(d, { value, done: false }),
            close() {
              end();
              fulfil(d, { value: undefined, done: true });
            },
            error(e) {
              end();
              d.reject(e);
            },
          });
          return d.promise;
        });
      },
      return(value) {
        return iterate(this, (i) => {
          const result = () => ({ value, done: true });
          if (i.over) return resolved(result());
          i.over = true;
          const cancelled = i.preventCancel ? undefined : cancelStream(i.reader.stream, value);
          release(i.reader);
          return next(resolved(cancelled), result);
        });
      },
    });
    const noIterator = () => { throw wrong('the value cannot be iterated'); };
    const fromItems = (items) => {
      if (!isObject(items)) throw wrong('the value cannot be iterated');
      const method = items[Symbol.asyncIterator] ?? undefined;
      const iterator = apply(method ?? items[Symbol.iterator] ?? noIterator, items, []);
      if (!isObject(iterator)) throw wrong('the iterator is not an object');
      const step = iterator.next;
      const sync = method === undefined;
      const checkedResult = (result) => {
        if (!isObject(result)) throw wrong('the result of an iterator is not an object');
        return result;
      };
      const ask = calling(iterator, step);
      const finish = forLater((end, args) => apply(end, iterator, args), iterator);
      const endOf = () => {
        const end = iterator.return;
        return end === undefined || end === null ? undefined : (...args) => finish(end, args);
      };
      const pull = () => next(ask(), (result) => {
        if (checkedResult(result).done) return closeDefault(c);
        const { value } = result;
        return sync ? next(resolved(value), (v) => enqueueDefault(c, v), (e) => {
          // One of the sync kind is closed when what it gave fails.
          try {
            endOf()?.();
          } catch {}
          throw e;
        }) : enqueueDefault(c, value);
      });
      const cancel = (reason) => {
        let end;
        try {
          end = endOf();
          if (end === undefined) return resolved(undefined);
          if (sync) {
            // Its answer is there at once, and what it holds is waited for.
            return next(resolved(checkedResult(end(reason)).value), () => {});
          }
          return next(resolved(end(reason)), (result) => { checkedResult(result); });
        } catch (e) {
          return rejected(e);
        }
      };
      const stream = createReadable(nothing, pull, cancel, 0);
      const c = readable(stream).controller;
      return stream;
    };

    // ----- tee -----

    // What the two ways have in common: both branches have to be cancelled.
    const cancelBoth = (r, state) => listMap([0, 1], (i) => (reason) => {
      state.gone[i] = true;
      state.reasons[i] = reason;
      if (state.gone[1 - i]) state.over.resolve(cancelStream(r, state.reasons));
      return state.over.promise;
    });
    const newTee = () => ({ gone: [false, false], reasons: [undefined, undefined], over: defer() });
    const teeDefault = (r) => {
      const reader = newReader(r, false);
      const state = newTee();
      const { gone, over } = state;
      let reading = false;
      let again = false;
      const both = (f) => listEach([0, 1], (i) => { if (!gone[i]) f(controllers[i]); });
      const finish = () => { if (!gone[0] || !gone[1]) over.resolve(undefined); };
      const pull = () => {
        if (reading) {
          again = true;
          return resolved(undefined);
        }
        reading = true;
        read(reader, {
          chunk: (chunk) => queueMicrotask(() => {
            again = false;
            both((c) => enqueueDefault(c, chunk));
            reading = false;
            if (again) pull();
          }),
          close() {
            reading = false;
            both(closeDefault);
            finish();
          },
          error() { reading = false; },
        });
        return resolved(undefined);
      };
      const branches = listMap(cancelBoth(r, state), (cancel) => createReadable(nothing, pull, cancel));
      const controllers = listMap(branches, (b) => readable(b).controller);
      next(reader.closed.promise, undefined, (e) => {
        for (const c of each(controllers)) c.fail(e);
        finish();
      });
      return branches;
    };
    const teeBytes = (r) => {
      let reader = newReader(r, false);
      const state = newTee();
      const { gone, over } = state;
      let reading = false;
      const again = [false, false];
      const finish = () => { if (!gone[0] || !gone[1]) over.resolve(undefined); };
      const failBoth = (e) => listEach(controllers, (c) => c.fail(e));
      const watch = (own) => next(own.closed.promise, undefined, (e) => {
        if (own !== reader) return;
        failBoth(e);
        finish();
      });
      const change = (bytes) => {
        if (reader.bytes === bytes) return;
        release(reader);
        watch(reader = newReader(r, bytes));
      };
      const copyOf = (chunk) => {
        try {
          return new Uint8Array(chunk.buffer.slice(chunk.byteOffset, chunk.byteOffset + chunk.byteLength));
        } catch (e) {
          failBoth(e);
          over.resolve(cancelStream(r, e));
          return null;
        }
      };
      const goOn = () => {
        reading = false;
        if (again[0]) pulls[0]();
        else if (again[1]) pulls[1]();
      };
      const pullDefault = () => {
        change(false);
        read(reader, {
          chunk: (chunk) => queueMicrotask(() => {
            again[0] = again[1] = false;
            const second = gone[0] || gone[1] ? chunk : copyOf(chunk);
            if (second === null) return;
            if (!gone[0]) enqueueBytes(controllers[0], chunk);
            if (!gone[1]) enqueueBytes(controllers[1], second);
            goOn();
          }),
          close() {
            reading = false;
            listEach(controllers, (c, i) => { if (!gone[i]) closeBytes(c); });
            for (const c of each(controllers)) if (c.views.length > 0) respond(c, 0);
            finish();
          },
          error() { reading = false; },
        });
      };
      const pullView = (view, mine) => {
        change(true);
        const c = controllers[mine];
        const other = controllers[1 - mine];
        readView(reader, view, 1, {
          chunk: (chunk) => queueMicrotask(() => {
            again[0] = again[1] = false;
            if (!gone[1 - mine]) {
              const copy = copyOf(chunk);
              if (copy === null) return;
              if (!gone[mine]) respondView(c, chunk);
              enqueueBytes(other, copy);
            } else if (!gone[mine]) respondView(c, chunk);
            goOn();
          }),
          close(chunk) {
            reading = false;
            if (!gone[mine]) closeBytes(c);
            if (!gone[1 - mine]) closeBytes(other);
            if (chunk !== undefined) {
              if (!gone[mine]) respondView(c, chunk);
              if (!gone[1 - mine] && other.views.length > 0) respond(other, 0);
            }
            finish();
          },
          error() { reading = false; },
        });
      };
      const pulls = listMap([0, 1], (i) => () => {
        if (reading) {
          again[i] = true;
          return resolved(undefined);
        }
        reading = true;
        const q = requestFor(controllers[i]);
        if (q === null) pullDefault();
        else pullView(q.view, i);
        return resolved(undefined);
      });
      const branches = listMap(cancelBoth(r, state), (cancel, i) => createBytes(pulls[i], cancel));
      const controllers = listMap(branches, (b) => readable(b).controller);
      watch(reader);
      return branches;
    };

    // ----- writable streams -----

    let writable;
    let writerOf;
    let isWritable;
    let sinkOf;
    // In the queue after the last chunk.
    const CLOSE = {};
    const room = (c) => c.mark - c.queue.size;
    const isClosing = (w) => w.closeRequest !== null || w.closeRunning !== null;
    const isSettled = (w) => w.state === 'closed' || w.state === 'errored';
    const refuseReady = (writer, e) => {
      if (writer.ready.open) refuse(writer.ready, e);
      else writer.ready = failed(e);
    };
    const setPressure = (w, pressure) => {
      if (w.writer !== null && pressure !== w.pressure) {
        if (pressure) w.writer.ready = defer();
        else fulfil(w.writer.ready);
      }
      w.pressure = pressure;
    };
    const failWriter = (w) => {
      if (w.closeRequest !== null) {
        refuse(w.closeRequest, w.error);
        w.closeRequest = null;
      }
      if (w.writer !== null) refuse(w.writer.closed, w.error);
    };
    const finishErroring = (w) => {
      w.state = 'errored';
      w.controller.queue = newQueue();
      for (const d of each(listSplice(w.requests, 0))) d.reject(w.error);
      const { abort } = w;
      if (abort === null) return failWriter(w);
      w.abort = null;
      if (abort.late) {
        abort.d.reject(w.error);
        return failWriter(w);
      }
      const c = w.controller;
      const result = c.abort(abort.reason);
      forgetSink(c);
      return void next(result, () => {
        abort.d.resolve(undefined);
        failWriter(w);
      }, (e) => {
        abort.d.reject(e);
        failWriter(w);
      });
    };
    const startErroring = (w, reason) => {
      w.state = 'erroring';
      w.error = reason;
      if (w.writer !== null) refuseReady(w.writer, reason);
      if (w.writeRunning === null && w.closeRunning === null && w.controller.started) finishErroring(w);
    };
    const failWritable = (w, e) => (w.state === 'writable' ? startErroring(w, e) : finishErroring(w));
    const abortStream = (w, reason) => {
      if (isSettled(w)) return resolved(undefined);
      w.controller.aborter.abort(reason);
      if (isSettled(w)) return resolved(undefined);
      if (w.abort !== null) return w.abort.d.promise;
      const late = w.state === 'erroring';
      const d = defer();
      w.abort = { d, reason: late ? undefined : reason, late };
      if (!late) startErroring(w, reason);
      return d.promise;
    };
    const closeStream = (w) => {
      if (isSettled(w)) return rejected(wrong(`the stream is ${w.state}`));
      const d = w.closeRequest = defer();
      if (w.writer !== null && w.pressure && w.state === 'writable') fulfil(w.writer.ready);
      enqueue(w.controller.queue, CLOSE, 0);
      advance(w.controller);
      return d.promise;
    };
    const forgetSink = (c) => { c.write = c.close = c.abort = c.size = undefined; };
    const failSink = (c, e) => {
      if (c.stream.state !== 'writable') return;
      forgetSink(c);
      startErroring(c.stream, e);
    };
    const advance = (c) => {
      const w = c.stream;
      if (!c.started || w.writeRunning !== null) return;
      if (w.state === 'erroring') return finishErroring(w);
      if (isEmpty(c.queue)) return;
      const value = c.queue.items[c.queue.head];
      if (value === CLOSE) {
        const d = w.closeRunning = w.closeRequest;
        w.closeRequest = null;
        dequeue(c.queue);
        const result = c.close();
        forgetSink(c);
        next(result, () => {
          d.resolve(undefined);
          w.closeRunning = null;
          if (w.state === 'erroring') {
            w.error = undefined;
            if (w.abort !== null) w.abort.d.resolve(undefined);
            w.abort = null;
          }
          w.state = 'closed';
          if (w.writer !== null) fulfil(w.writer.closed);
        }, (e) => {
          d.reject(e);
          w.closeRunning = null;
          if (w.abort !== null) w.abort.d.reject(e);
          w.abort = null;
          failWritable(w, e);
        });
        return;
      }
      const d = w.writeRunning = listShift(w.requests);
      next(c.write(value), () => {
        d.resolve(undefined);
        w.writeRunning = null;
        dequeue(c.queue);
        if (!isClosing(w) && w.state === 'writable') setPressure(w, room(c) <= 0);
        advance(c);
      }, (e) => {
        if (w.state === 'writable') forgetSink(c);
        d.reject(e);
        w.writeRunning = null;
        failWritable(w, e);
      });
    };
    const makeSink = (w, begin, write, close, abort, mark, size) => {
      const c = w.controller = {
        stream: w, queue: newQueue(), started: false, write, close, abort, mark, size, self: null, aborter: new (the('AbortController'))(),
      };
      c.self = new WritableStreamDefaultController(only, c);
      setPressure(w, room(c) <= 0);
      next(resolved(begin(c.self)), () => {
        c.started = true;
        advance(c);
      }, (e) => {
        c.started = true;
        failWritable(w, e);
      });
      return c;
    };
    const newSinkState = () => ({
      state: 'writable', error: undefined, writer: null, controller: null, requests: [], writeRunning: null, closeRequest: null, closeRunning: null, abort: null, pressure: false,
    });
    const newWriter = (w) => {
      if (w.writer !== null) throw wrong('the stream is locked');
      const writer = w.writer = { stream: w, ready: null, closed: null };
      if (w.state === 'writable') writer.ready = !isClosing(w) && w.pressure ? defer() : done();
      else writer.ready = w.state === 'closed' ? done() : failed(w.error);
      writer.closed = w.state === 'closed' ? done() : w.state === 'errored' ? failed(w.error) : defer();
      return writer;
    };
    const releaseWriter = (writer) => {
      const e = released();
      refuseReady(writer, e);
      if (writer.closed.open) refuse(writer.closed, e);
      else writer.closed = failed(e);
      writer.stream.writer = null;
      writer.stream = null;
    };
    const write = (writer, chunk) => {
      const w = writer.stream;
      const c = w.controller;
      let size = 1;
      if (c.size !== undefined) {
        try {
          size = c.size(chunk);
        } catch (e) {
          failSink(c, e);
        }
      }
      if (w !== writer.stream) return rejected(released());
      if (w.state === 'errored') return rejected(w.error);
      if (isClosing(w) || w.state === 'closed') return rejected(wrong('the stream is closed'));
      if (w.state === 'erroring') return rejected(w.error);
      const d = defer();
      listPush(w.requests, d);
      try {
        enqueue(c.queue, chunk, size);
      } catch (e) {
        failSink(c, e);
        return d.promise;
      }
      if (!isClosing(w) && w.state === 'writable') setPressure(w, room(c) <= 0);
      advance(c);
      return d.promise;
    };
    const createWritable = (begin, write, close, abort, mark, size) => {
      const stream = new WritableStream(only, newSinkState());
      makeSink(writable(stream), begin, write, close, abort, mark, size);
      return stream;
    };
    class WritableStream {
      #w;
      constructor(sink, strategy) {
        if (sink === only) {
          this.#w = strategy;
          return;
        }
        if (sink !== undefined && !isObject(sink)) throw wrong('the sink has to be an object');
        const plan = strategyOf(strategy);
        const from = sink ?? {};
        const abort = callback(from, 'abort');
        const close = callback(from, 'close');
        const begin = callback(from, 'start');
        const { type } = from;
        const write = callback(from, 'write');
        if (type !== undefined) throw new RangeError('a sink has no type');
        const size = sizeOf(plan);
        const mark = markOf(plan, 1);
        const writes = calling(sink, write);
        let self;
        this.#w = newSinkState();
        makeSink(this.#w, (c) => {
          self = c;
          return begin === undefined ? undefined : apply(begin, sink, [c]);
        }, (chunk) => writes(chunk, self), calling(sink, close), calling(sink, abort), mark, size);
      }
      static {
        writable = (stream) => stream.#w;
        isWritable = (stream) => typeof stream === 'object' && stream !== null && #w in stream;
      }
      get locked() { return this.#w.writer !== null; }
      abort(reason = undefined) {
        if (!isWritable(this)) return rejected(wrong('not a WritableStream'));
        return this.#w.writer !== null ? rejected(wrong('the stream is locked')) : abortStream(this.#w, reason);
      }
      close() {
        if (!isWritable(this)) return rejected(wrong('not a WritableStream'));
        if (this.#w.writer !== null) return rejected(wrong('the stream is locked'));
        return isClosing(this.#w) ? rejected(wrong('the stream is being closed')) : closeStream(this.#w);
      }
      getWriter() { return this.#w && new WritableStreamDefaultWriter(this); }
    }
    defineProperty(WritableStream, 'length', { value: 0 });
    class WritableStreamDefaultWriter {
      #writer;
      constructor(stream) {
        need(arguments, 1);
        if (!isWritable(stream)) throw wrong("parameter 1 is not of type 'WritableStream'");
        this.#writer = newWriter(writable(stream));
      }
      static { writerOf = (it) => it.#writer; }
      get closed() { return closedOf(this, writerOf); }
      get desiredSize() {
        const w = this.#writer.stream;
        if (w === null) throw released();
        return w.state === 'errored' || w.state === 'erroring' ? null : w.state === 'closed' ? 0 : room(w.controller);
      }
      get ready() {
        try {
          return this.#writer.ready.promise;
        } catch (e) {
          return rejected(e);
        }
      }
      #with(f) {
        const w = this.#writer.stream;
        return w === null ? rejected(released()) : f(w);
      }
      abort(reason = undefined) { return #writer in this ? this.#with((w) => abortStream(w, reason)) : rejected(wrong('not a writer')); }
      close() {
        if (!(#writer in this)) return rejected(wrong('not a writer'));
        return this.#with((w) => (isClosing(w) ? rejected(wrong('the stream is being closed')) : closeStream(w)));
      }
      releaseLock() { if (this.#writer.stream !== null) releaseWriter(this.#writer); }
      write(chunk = undefined) { return #writer in this ? this.#with(() => write(this.#writer, chunk)) : rejected(wrong('not a writer')); }
    }
    // One chunk, as with a writer that is there only for that.
    internals.writeOnce = (stream, chunk) => {
      if (!isWritable(stream)) return rejected(wrong('not a WritableStream'));
      const w = writable(stream);
      if (w.writer !== null) return rejected(wrong('the stream is locked'));
      const writer = newWriter(w);
      const done = write(writer, chunk);
      releaseWriter(writer);
      return done;
    };
    class WritableStreamDefaultController {
      #c;
      constructor(key = undefined, c = undefined) { guard(key); this.#c = c; }
      static { sinkOf = (it) => it.#c; }
      get signal() { return this.#c.aborter.signal; }
      error(e = undefined) { failSink(this.#c, e); }
    }

    // ----- pipes -----

    const pipe = (r, w, { preventAbort, preventCancel, preventClose, signal }) => {
      const reader = newReader(r, false);
      const writer = newWriter(w);
      r.disturbed = true;
      const d = defer();
      let over = false;
      let last = resolved(undefined);
      let onAbort;
      const finalize = (isError, e) => {
        releaseWriter(writer);
        release(reader);
        if (onAbort !== undefined) signal.removeEventListener('abort', onAbort);
        if (isError) d.reject(e);
        else d.resolve(undefined);
      };
      // What has been read is written, even if there will be no more.
      const written = () => {
        const now = last;
        return next(now, () => (now === last ? undefined : written()));
      };
      const end = (action, isError, e) => {
        if (over) return;
        over = true;
        const go = () => {
          if (action === undefined) finalize(isError, e);
          else next(action(), () => finalize(isError, e), (other) => finalize(true, other));
        };
        if (w.state === 'writable' && !isClosing(w)) next(written(), go);
        else go();
      };
      const step = () => {
        if (over) return;
        next(writer.ready.promise, () => {
          if (over) return;
          read(reader, {
            chunk(chunk) {
              // Never while the source is still busy giving it.
              last = next(resolved(undefined), () => next(write(writer, chunk), nothing, nothing));
              next(resolved(undefined), step);
            },
            close: nothing,
            error: nothing,
          });
        }, nothing);
      };
      if (signal !== undefined) {
        onAbort = () => {
          const { reason } = signal;
          end(() => {
            const all = [];
            if (!preventAbort) listPush(all, w.state === 'writable' ? abortStream(w, reason) : resolved(undefined));
            if (!preventCancel) listPush(all, r.state === 'readable' ? cancelStream(r, reason) : resolved(undefined));
            const both = defer();
            let left = all.length;
            if (left === 0) both.resolve(undefined);
            for (const p of each(all)) next(p, () => { if (--left === 0) both.resolve(undefined); }, both.reject);
            return both.promise;
          }, true, reason);
        };
        if (signal.aborted) {
          onAbort();
          return d.promise;
        }
        signal.addEventListener('abort', onAbort);
      }
      // Errors go in both directions, and the end goes in both, too.
      const sourceFailed = () => end(preventAbort ? undefined : () => abortStream(w, r.error), true, r.error);
      const targetFailed = () => end(preventCancel ? undefined : () => cancelStream(r, w.error), true, w.error);
      const sourceClosed = () => end(preventClose ? undefined : () => {
        if (isClosing(w) || w.state === 'closed') return resolved(undefined);
        return w.state === 'errored' ? rejected(w.error) : closeStream(w);
      }, false);
      if (r.state === 'errored') sourceFailed();
      else next(reader.closed.promise, undefined, () => { if (r.state === 'errored') sourceFailed(); });
      if (w.state === 'errored') targetFailed();
      else next(writer.closed.promise, undefined, () => { if (w.state === 'errored') targetFailed(); });
      if (r.state === 'closed') sourceClosed();
      else next(reader.closed.promise, () => { sourceClosed(); }, nothing);
      if (isClosing(w) || w.state === 'closed') {
        const e = wrong('the target is closed');
        end(preventCancel ? undefined : () => cancelStream(r, e), true, e);
      }
      step();
      return d.promise;
    };

    // ----- transform streams -----

    const makeTransform = (begin, transform, flush, cancel, writePlan, readPlan) => {
      const started = defer();
      // Both sides start two turns after it, as if each had been given the promise.
      const begun = () => next(next(started.promise));
      const t = { readable: null, writable: null, pressure: undefined, change: null, finish: null, transform, flush, cancel };
      const forgetAll = () => { t.transform = t.flush = t.cancel = undefined; };
      const press = (pressure) => {
        if (t.change !== null) t.change.resolve(undefined);
        t.change = defer();
        t.pressure = pressure;
      };
      const unblock = () => { if (t.pressure) press(false); };
      const failWriting = (e) => {
        forgetAll();
        failSink(w.controller, e);
        unblock();
      };
      t.fail = (e) => {
        r.controller.fail(e);
        failWriting(e);
      };
      t.enqueue = (chunk) => {
        const c = r.controller;
        if (!isOpen(c)) throw wrong('the readable side is closed');
        try {
          enqueueDefault(c, chunk);
        } catch (e) {
          failWriting(e);
          throw r.error;
        }
        if (!c.wants() !== t.pressure) press(true);
      };
      t.terminate = () => {
        closeDefault(r.controller);
        failWriting(wrong('the stream has been terminated'));
      };
      const change = (chunk) => next(t.transform(chunk), undefined, (e) => {
        t.fail(e);
        throw e;
      });
      // Either side may end it, and the other one then waits for the same.
      const finish = (run, after, failedAfter) => {
        if (t.finish !== null) return t.finish.promise;
        const d = t.finish = defer();
        const result = run();
        forgetAll();
        next(result, () => after(d), (e) => {
          failedAfter(e);
          d.reject(e);
        });
        return d.promise;
      };
      const writableStream = createWritable(begun, (chunk) => {
        if (!t.pressure) return change(chunk);
        return next(t.change.promise, () => {
          if (w.state === 'erroring') throw w.error;
          return change(chunk);
        });
      }, () => finish(() => t.flush(), (d) => {
        if (r.state === 'errored') return d.reject(r.error);
        closeDefault(r.controller);
        return d.resolve(undefined);
      }, (e) => r.controller.fail(e)), (reason) => finish(() => t.cancel(reason), (d) => {
        if (r.state === 'errored') return d.reject(r.error);
        r.controller.fail(reason);
        return d.resolve(undefined);
      }, (e) => r.controller.fail(e)), writePlan.mark, writePlan.size);
      const w = writable(writableStream);
      const readableStream = createReadable(begun, () => {
        press(false);
        return t.change.promise;
      }, (reason) => finish(() => t.cancel(reason), (d) => {
        if (w.state === 'errored') return d.reject(w.error);
        failSink(w.controller, reason);
        unblock();
        return d.resolve(undefined);
      }, (e) => {
        failSink(w.controller, e);
        unblock();
      }), readPlan.mark, readPlan.size);
      const r = readable(readableStream);
      t.readable = readableStream;
      t.writable = writableStream;
      press(true);
      started.resolve(begin(t));
      return t;
    };
    let transformer;
    class TransformStream {
      #t;
      constructor(given, writableStrategy, readableStrategy) {
        if (given !== undefined && !isObject(given)) throw wrong('the transformer has to be an object');
        const writePlan = strategyOf(writableStrategy);
        const readPlan = strategyOf(readableStrategy);
        const from = given ?? {};
        const cancel = callback(from, 'cancel');
        const flush = callback(from, 'flush');
        const { readableType } = from;
        const begin = callback(from, 'start');
        const transform = callback(from, 'transform');
        const { writableType } = from;
        if (readableType !== undefined || writableType !== undefined) throw new RangeError('a transformer has no types');
        const reads = { mark: markOf(readPlan, 0), size: sizeOf(readPlan) };
        const writes = { mark: markOf(writePlan, 1), size: sizeOf(writePlan) };
        let self;
        const transforms = calling(given, transform);
        const flushes = calling(given, flush);
        this.#t = makeTransform((t) => {
          self = new TransformStreamDefaultController(only, t);
          return begin === undefined ? undefined : apply(begin, given, [self]);
        }, (chunk) => {
          if (transform !== undefined) return transforms(chunk, self);
          try {
            transformer(self).enqueue(chunk);
            return resolved(undefined);
          } catch (e) {
            return rejected(e);
          }
        }, () => flushes(self), calling(given, cancel), writes, reads);
      }
      get readable() { return this.#t.readable; }
      get writable() { return this.#t.writable; }
    }
    defineProperty(TransformStream, 'length', { value: 0 });
    class TransformStreamDefaultController {
      #t;
      constructor(key = undefined, t = undefined) { guard(key); this.#t = t; }
      static { transformer = (it) => it.#t; }
      get desiredSize() { return desired(readable(this.#t.readable).controller); }
      enqueue(chunk = undefined) { this.#t.enqueue(chunk); }
      error(e = undefined) { this.#t.fail(e); }
      terminate() { this.#t.terminate(); }
    }
    // For interfaces that are such a pair: `transform(chunk, enqueue)` and
    // `flush(enqueue)`, whose errors end it.
    internals.transformPair = (transform, flush) => {
      const plan = (mark) => ({ mark, size: () => 1 });
      let enqueue;
      return makeTransform((t) => { enqueue = t.enqueue; }, calling(undefined, (chunk) => transform(chunk, enqueue)), calling(undefined, () => flush(enqueue)),
        calling(undefined, nothing), plan(1), plan(0));
    };
    // Bytes that stay with whoever has them: the page gets copies.
    internals.byteStream = (length, read) => {
      let at = 0;
      const stream = createBytes(() => {
        const { controller } = readable(stream);
        const size = Math.min(length - at, 1 << 18);
        if (size > 0) {
          try {
            enqueueBytes(controller, read(at, size));
          } catch (e) {
            return rejected(e);
          }
          at += size;
        }
        if (at >= length) {
          closeBytes(controller);
          if (controller.views.length > 0) respond(controller, 0);
        }
        return resolved(undefined);
      }, () => resolved(undefined));
      return stream;
    };

    // ----- strategies -----

    // The same function for all of them.
    const count = { size: () => 1 }.size;
    const byteLength = { size: (chunk) => chunk.byteLength }.size;
    const strategy = (init) => {
      if (!isObject(init)) throw wrong('the strategy needs an object');
      if (init.highWaterMark === undefined) throw wrong("'highWaterMark' is required");
      return +init.highWaterMark;
    };
    class ByteLengthQueuingStrategy {
      #mark;
      constructor(init) { this.#mark = strategy(init); }
      get highWaterMark() { return this.#mark; }
      get size() { return this.#mark === undefined ? undefined : byteLength; }
    }
    class CountQueuingStrategy {
      #mark;
      constructor(init) { this.#mark = strategy(init); }
      get highWaterMark() { return this.#mark; }
      get size() { return this.#mark === undefined ? undefined : count; }
    }

    const made = {
      ReadableStream, ReadableStreamDefaultReader, ReadableStreamBYOBReader, ReadableStreamDefaultController, ReadableByteStreamController,
      ReadableStreamBYOBRequest, WritableStream, WritableStreamDefaultWriter, WritableStreamDefaultController, TransformStream,
      TransformStreamDefaultController, ByteLengthQueuingStrategy, CountQueuingStrategy,
    };
    for (const name in made) tag(made[name]);
    return made;
  });
  // The bytes are not copied before somebody reads them.
  const byteStream = (bytes) => {
    the('ReadableStream');
    return internals.byteStream(bytes.length, (at, size) => bytes.slice(at, at + size));
  };

  section('TextDecoderStream TextEncoderStream', () => {
    const converting = (each, end) => (the('TransformStream'), internals.transformPair)(each, end);
    const isBytes = (v) => ArrayBuffer.isView(v) || /^\[object (?:Shared)?ArrayBuffer\]$/.test(apply(objectPrototype.toString, v, []));
    class TextDecoderStream {
      #decoder; #pair;
      constructor(label = 'utf-8', options = undefined) {
        const decoder = this.#decoder = new (the('TextDecoder'))(label, options);
        this.#pair = converting((chunk, push) => {
          if (!isBytes(chunk)) throw new TypeError('the chunk is not a BufferSource');
          const text = decoder.decode(chunk, { stream: true });
          if (text) push(text);
        }, (push) => {
          const text = decoder.decode();
          if (text) push(text);
        });
      }
      get encoding() { return this.#decoder.encoding; }
      get fatal() { return this.#decoder.fatal; }
      get ignoreBOM() { return this.#decoder.ignoreBOM; }
      get readable() { return this.#pair.readable; }
      get writable() { return this.#pair.writable; }
    }
    class TextEncoderStream {
      #pair;
      constructor() {
        // The first half of a character, whose other half may still come.
        let half = '';
        this.#pair = converting((chunk, push) => {
          let text = half + `${chunk}`;
          const last = text.charCodeAt(text.length - 1);
          half = last >= 0xd800 && last < 0xdc00 ? text[text.length - 1] : '';
          if (half) text = text.slice(0, -1);
          if (text) push(native.encode(text));
        }, (push) => { if (half) push(native.encode(half)); });
      }
      get encoding() { return 'utf-8'; }
      get readable() { return this.#pair.readable; }
      get writable() { return this.#pair.writable; }
    }
    tag(TextDecoderStream);
    tag(TextEncoderStream);
    return { TextDecoderStream, TextEncoderStream };
  });
