
  // ===== prelude_mse.js: Media Source Extensions =====

  // The host reads and keeps what is appended, see `SourceOrder` in media.rs.
  // It does so at once; that the standard has it done in the background shows
  // only in when the events come. A source is attached by `open` in
  // prelude_media.js, which knows it by its record, `feedOf`.
  const sourceRegistry = window.FinalizationRegistry;
  const { register: watchSource, unregister: releaseSource } = sourceRegistry.prototype;
  section('MediaSource MediaSourceHandle SourceBuffer SourceBufferList', () => {
    const { ranges, pairs, duration: tellDuration, event, error: fail } = media().parts;
    // By the numbers in `source` of media.rs.
    const { 0: ADD, 1: APPEND, 2: REMOVE, 3: RESET, 4: RETYPE, 5: SET, 6: BUFFERED, 7: DROP, 8: DURATION, 9: ENDED } = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9];
    const badState = (why) => new DOMException(why, 'InvalidStateError');
    const full = () => new DOMException('there is no room for more media', 'QuotaExceededError');
    const send = (target, type) => dispatch(target, new Event(type), true);
    const fire = (target, type) => native.task(() => send(target, type));
    const order = (m, what, ...args) => (m.s === null ? false : rare(8).player(12, m.s.id, what, ...each(args)));
    const supported = (type) => rare(8).player(13, type);
    const generated = type => /^\s*audio\/(mpeg|aac)\s*(?:;|$)/i.test(type);
    const finite = (v) => {
      v = Number(v);
      if (!Number.isFinite(v)) throw new TypeError('the value is not a finite number');
      return v;
    };
    const isBytes = (v) => typeof v === 'object' && v !== null
      && (ArrayBuffer.isView(v) || v instanceof ArrayBuffer || (native.kind(v) === 6 && native.kinOf?.(0, v) !== undefined));

    // ----- lists -----

    let setList;
    class SourceBufferList extends EventTarget {
      #items = [];
      constructor(key) { guard(key); super(); }
      get length() { return this.#items.length; }
      [Symbol.iterator]() { return listSlice(this.#items)[Symbol.iterator](); }
      static {
        setList = (list, items) => {
          const before = list.#items.length;
          list.#items = items;
          for (let i = 0; i < Math.max(before, items.length); i++) {
            if (i < items.length) defineProperty(list, i, { value: items[i], enumerable: true, configurable: true });
            else delete list[i];
          }
        };
      }
    }
    // Of the buffers in it, those that count for the list.
    const refill = (list, buffers, type) => {
      setList(list, listMap(buffers, (b) => b.target));
      fire(list, type);
    };
    const isActive = (b) => b.active;

    // ----- the source, by its record -----

    const inBuffer = (b) => pairs(order(b.m, BUFFERED, b.id) || []);
    const endOf = (b) => listLast(inBuffer(b))?.[1] ?? 0;
    const lastEnd = (m) => listReduce(m.buffers, (end, b) => Math.max(end, endOf(b)), 0);
    const setDuration = (m, v) => {
      if (Object.is(v, m.duration)) return;
      m.duration = v;
      order(m, DURATION, v);
      if (m.pipe) notify(m);
      else if (m.s.ready > 0) tellDuration(m.el, m.s, v);
    };
    const reopen = (m) => {
      if (m.state !== 'ended') return;
      m.state = 'open';
      order(m, ENDED, false);
      notify(m);
      fire(m.source, 'sourceopen');
    };
    const end = (m, error) => {
      m.state = 'ended';
      fire(m.source, 'sourceended');
      if (error === undefined) {
        setDuration(m, lastEnd(m));
        order(m, ENDED, true);
        notify(m);
      } else if (m.pipe) notify(m, error === 'network' ? 2 : 3);
      else fail(m.el, m.s, error === 'network' ? 2 : 3, 'the media that script has given cannot be played');
    };
    const needsOpen = (m) => {
      if (m.state !== 'open') throw badState('the MediaSource is not open');
      if (listSome(m.buffers, (b) => b.updating)) throw badState('a SourceBuffer is being updated');
    };
    // What both lists of ranges have.
    const common = (a, b) => {
      const out = [];
      for (let i = 0, j = 0; i < a.length && j < b.length;) {
        const from = Math.max(a[i][0], b[j][0]);
        const to = Math.min(a[i][1], b[j][1]);
        if (from < to) listPush(out, [from, to]);
        if (a[i][1] < b[j][1]) i++;
        else j++;
      }
      return out;
    };
    const buffered = (m) => {
      const lists = listMap(listFilter(m.buffers, isActive), inBuffer);
      if (lists.length === 0) return [];
      if (m.state === 'ended') {
        const last = Math.max(...each(listMap(lists, (list) => listLast(list)?.[1] ?? 0)));
        for (const list of each(lists)) if (list.length > 0) listLast(list)[1] = last;
      }
      return listReduce(lists, common);
    };
    // `null` for all of it.
    const seekable = (m) => {
      if (Number.isNaN(m.duration)) return [];
      if (m.duration !== Infinity) return null;
      const here = buffered(m);
      if (m.live === null) return here.length === 0 ? [] : [[0, listLast(here)[1]]];
      if (here.length === 0) return [m.live];
      return [[Math.min(m.live[0], here[0][0]), Math.max(m.live[1], listLast(here)[1])]];
    };
    const forget = (b) => {
      b.turn++;
      b.updating = b.active = false;
      b.removed = true;
    };
    const attach = (m, el, s) => {
      m.el = el;
      m.s = s;
      m.state = 'open';
      native.task(() => { if (m.s === s) send(m.source, 'sourceopen'); });
    };
    const detach = (m) => {
      const { buffers } = m;
      m.state = 'closed';
      m.duration = NaN;
      m.el = m.s = m.live = null;
      m.buffers = [];
      if (listSome(buffers, isActive)) refill(m.active, [], 'removesourcebuffer');
      if (buffers.length > 0) refill(m.list, [], 'removesourcebuffer');
      listEach(buffers, forget);
      fire(m.source, 'sourceclose');
    };

    let feedOf;
    class MediaSource extends EventTarget {
      #m = {
        source: this, handle: undefined, pipe: null, state: 'closed', el: null, s: null, duration: NaN, live: null, buffers: [],
        list: new SourceBufferList(only), active: new SourceBufferList(only),
      };
      static {
        feedOf = (v) => (typeof v === 'object' && v !== null && #m in v ? v.#m : undefined);
      }
      get sourceBuffers() { return this.#m.list; }
      get activeSourceBuffers() { return this.#m.active; }
      get readyState() { return this.#m.state; }
      get duration() { return this.#m.duration; }
      set duration(v) {
        v = Number(v);
        if (Number.isNaN(v) || v < 0) throw new TypeError('the duration is not valid');
        const m = this.#m;
        needsOpen(m);
        const last = lastEnd(m);
        // The last sample may reach over the end, but not begin after it.
        if (v < last - 0.1) throw badState('there is media after this time: remove it first');
        setDuration(m, Math.max(v, last));
      }
      addSourceBuffer(type) {
        need(arguments, 1);
        type = `${type}`;
        const m = this.#m;
        if (type === '') throw new TypeError('the type is empty');
        if (!supported(type)) throw new DOMException(`media of the type '${type}' cannot be played`, 'NotSupportedError');
        if (m.state !== 'open') throw badState('the MediaSource is not open');
        const id = order(m, ADD, type);
        if (id === null) throw new DOMException('there are too many buffers', 'QuotaExceededError');
        if (typeof id !== 'number') throw badState('the MediaSource has no player');
        const buffer = new SourceBuffer(only, m, id, type);
        m.buffers = [...each(m.buffers), stateOf(buffer)];
        refill(m.list, m.buffers, 'addsourcebuffer');
        return buffer;
      }
      removeSourceBuffer(buffer) {
        need(arguments, 1);
        const m = this.#m;
        const b = stateOf(buffer);
        if (listIndexOf(m.buffers, b) < 0) throw new DOMException('the buffer is not one of this MediaSource', 'NotFoundError');
        const { active } = b;
        if (b.updating) {
          fire(buffer, 'abort');
          fire(buffer, 'updateend');
        }
        forget(b);
        m.buffers = listFilter(m.buffers, (other) => other !== b);
        if (active) refill(m.active, listFilter(m.buffers, isActive), 'removesourcebuffer');
        refill(m.list, m.buffers, 'removesourcebuffer');
        order(m, DROP, b.id);
        notify(m);
      }
      endOfStream(error = undefined) {
        if (error !== undefined && (error = `${error}`) !== 'network' && error !== 'decode') {
          throw new TypeError(`'${error}' is not a kind of error`);
        }
        needsOpen(this.#m);
        end(this.#m, error);
      }
      setLiveSeekableRange(start, end) {
        need(arguments, 2);
        [start, end] = each([finite(start), finite(end)]);
        if (this.#m.state !== 'open') throw badState('the MediaSource is not open');
        if (start < 0 || start > end) throw new TypeError('the range is not valid');
        this.#m.live = [start, end];
        notify(this.#m);
      }
      clearLiveSeekableRange() {
        if (this.#m.state !== 'open') throw badState('the MediaSource is not open');
        this.#m.live = null;
        notify(this.#m);
      }
      static isTypeSupported(type) {
        need(arguments, 1);
        return supported(`${type}`);
      }
      static get canConstructInDedicatedWorker() { return takesSources; }
      get handle() {
        const m = this.#m;
        if (m.handle === undefined) {
          const { 0: near, 1: far } = work().twoPipes();
          m.pipe = near;
          near.hear = message => {
            if (message === null) {
              if (m.s !== null) detach(m);
              work().closePipe(near);
            } else if (m.s === null) {
              attach(m, null, { id: message.data[0], position: message.data[1] });
            } else m.s.position = message.data[1];
          };
          work().startPipe(near);
          m.handle = new MediaSourceHandle(only, far);
        }
        return m.handle;
      }
    }
    if (!internals.dedicated) delete MediaSource.prototype.handle;

    // The port travels with the handle, never in MessageEvent.ports. The
    // element owns the player. Only the worker has SourceBuffers. Send their
    // numbers so buffered and seekable read the same stock on either side.
    const handles = new WeakMap();
    const unused = new sourceRegistry(pipe => work().closePipe(pipe));
    internals.detachSource = handle => {
      apply(releaseSource, unused, [handle]);
      handle.pipe = null;
    };
    class MediaSourceHandle {
      constructor(key, pipe) {
        guard(key);
        const handle = { pipe, assigned: false, used: false, feed: null };
        handles.set(this, handle);
        if (pipe.id) {
          // Listen for peer closure even before attachment. The port table
          // holds the pipe, but must not keep the wrapper alive.
          pipe.target = null;
          pipe.hear = message => { if (message === null) work().closePipe(pipe); };
          apply(watchSource, unused, [this, pipe, handle]);
          work().startPipe(pipe);
        }
      }
    }
    internals.sourceHandle = value => handles.get(value);
    const notify = (m, code = 0) => {
      if (!m.pipe || !m.s) return;
      const ids = listMap(listFilter(m.buffers, isActive), b => b.id);
      work().send(m.pipe, [code, m.state, m.duration, m.live, ids]);
    };
    const remoteFeed = handle => {
      const m = { state: 'closed', duration: NaN, live: null, buffers: [], s: null };
      const position = at => work().send(handle.pipe, [m.s.id, at]);
      return {
        isFree: () => !handle.used && handle.pipe !== null && !handle.pipe.closed,
        attach(el, s) {
          handle.used = true;
          m.s = s;
          const pipe = handle.pipe;
          const weak = new WeakRef(el);
          pipe.hear = message => {
            if (m.s === null) return;
            const el = weak.deref();
            if (el === undefined) return work().closePipe(pipe);
            if (message === null || message.data[0] >= 2) {
              if (message === null) work().closePipe(pipe);
              s.seeking = false;
              fail(el, s, message?.data[0] ?? 3, 'the worker media source ended unexpectedly');
              return;
            }
            const [code, state, duration, live, ids] = each(message.data);
            m.state = state;
            m.duration = duration;
            m.live = live;
            m.buffers = listMap(ids, id => ({ m, id, active: true }));
            if (s.ready > 0 && !Number.isNaN(duration)) tellDuration(el, s, duration);
            if (code === 1) event(el, s, 'progress');
          };
          work().startPipe(pipe);
          position(s.position);
        },
        position,
        detach() {
          m.s = null;
          work().closePipe(handle.pipe);
          handle.pipe.hear = null;
        },
        duration: told => Number.isNaN(m.duration) ? told : m.duration,
        buffered: () => buffered(m),
        seekable: () => seekable(m),
      };
    };
    // What prelude_media.js asks of a source.
    const known = new WeakMap();
    internals.feedOf = (v) => {
      const handle = handles.get(v);
      if (handle) return handle.feed ??= remoteFeed(handle);
      const m = feedOf(v);
      if (m === undefined) return undefined;
      let feed = known.get(m);
      if (feed === undefined) {
        feed = {
          isFree: () => m.state === 'closed',
          attach: (el, s) => attach(m, el, s),
          detach: () => detach(m),
          duration: (told) => (Number.isNaN(m.duration) ? told : m.duration),
          buffered: () => buffered(m),
          seekable: () => seekable(m),
        };
        known.set(m, feed);
      }
      return feed;
    };

    // ----- a buffer -----

    let stateOf;
    // Whether it can be changed now.
    const usable = (b) => {
      if (b.removed) throw badState('the SourceBuffer has been removed');
      if (b.updating) throw badState('the SourceBuffer is being updated');
    };
    // Tells the host how samples are taken from now on.
    const change = (b, settings) => {
      const next = { mode: b.mode, offset: b.offset, from: b.from, to: b.to, ...settings };
      if (order(b.m, SET, b.id, next.offset, next.mode === 'sequence', next.from, next.to) !== true) {
        throw badState('a segment has not come completely');
      }
      assign(b, next);
    };
    // `done` ends the update that begins here, unless it is aborted.
    const update = (b, done) => {
      b.updating = true;
      const turn = ++b.turn;
      native.task(() => {
        if (b.turn !== turn) return;
        send(b.target, 'updatestart');
        native.task(() => {
          if (b.turn !== turn) return;
          done();
        });
      });
    };
    const over = (b) => {
      b.updating = b.removing = false;
      send(b.target, 'update');
      send(b.target, 'updateend');
    };
    const appended = (b, { 0: damaged, 1: length, 2: offset, 3: last }) => {
      const { m } = b;
      if (length !== null) {
        if (Number.isNaN(m.duration)) setDuration(m, length);
        if (!b.active) {
          b.active = true;
          refill(m.active, listFilter(m.buffers, isActive), 'addsourcebuffer');
        }
      }
      if (b.mode === 'sequence') b.offset = offset;
      if (last > m.duration) setDuration(m, last);
      if (damaged) {
        b.updating = false;
        send(b.target, 'error');
        send(b.target, 'updateend');
        if (m.state === 'open') end(m, 'decode');
        return;
      }
      if (m.pipe) notify(m, 1);
      else event(m.el, m.s, 'progress');
      over(b);
    };
    class SourceBuffer extends EventTarget {
      #b;
      constructor(key, m, id, type) {
        guard(key);
        super();
        this.#b = {
          target: this, m, id, updating: false, removing: false, removed: false, active: false, turn: 0,
          generated: generated(type), mode: generated(type) ? 'sequence' : 'segments', offset: 0, from: 0, to: Infinity,
        };
      }
      static {
        stateOf = (buffer) => buffer.#b;
      }
      get updating() { return this.#b.updating; }
      get buffered() {
        if (this.#b.removed) throw badState('the SourceBuffer has been removed');
        return ranges(inBuffer(this.#b));
      }
      get mode() { return this.#b.mode; }
      set mode(v) {
        v = `${v}`;
        if (v !== 'segments' && v !== 'sequence') return;
        const b = this.#b;
        usable(b);
        reopen(b.m);
        if (b.generated && v === 'segments') throw new TypeError('this format generates timestamps');
        change(b, { mode: v });
      }
      get timestampOffset() { return this.#b.offset; }
      set timestampOffset(v) {
        v = finite(v);
        const b = this.#b;
        usable(b);
        reopen(b.m);
        change(b, { offset: v });
      }
      get appendWindowStart() { return this.#b.from; }
      set appendWindowStart(v) {
        v = finite(v);
        const b = this.#b;
        usable(b);
        if (v < 0 || v >= b.to) throw new TypeError('the start is not before the end');
        change(b, { from: v });
      }
      get appendWindowEnd() { return this.#b.to; }
      set appendWindowEnd(v) {
        v = Number(v);
        const b = this.#b;
        usable(b);
        if (!(v > b.from)) throw new TypeError('the end is not after the start');
        change(b, { to: v });
      }
      appendBuffer(data) {
        need(arguments, 1);
        if (!isBytes(data)) throw new TypeError('the data are no bytes');
        const b = this.#b;
        usable(b);
        reopen(b.m);
        const done = order(b.m, APPEND, b.id, bytesOf(data), b.m.s.position);
        if (done === null) throw full();
        if (typeof done !== 'object') throw badState('the MediaSource has no player');
        update(b, () => appended(b, done));
      }
      abort() {
        const b = this.#b;
        if (b.removed) throw badState('the SourceBuffer has been removed');
        if (b.m.state !== 'open') throw badState('the MediaSource is not open');
        if (b.removing) throw badState('something is being removed');
        if (b.updating) {
          b.turn++;
          b.updating = false;
          fire(this, 'abort');
          fire(this, 'updateend');
        }
        order(b.m, RESET, b.id);
        change(b, { from: 0, to: Infinity });
      }
      remove(start, end) {
        need(arguments, 2);
        start = finite(start);
        end = Number(end);
        const b = this.#b;
        usable(b);
        if (!(start >= 0 && start <= b.m.duration)) throw new TypeError('the start is not within the media');
        if (!(end > start)) throw new TypeError('the end is not after the start');
        reopen(b.m);
        order(b.m, REMOVE, b.id, start, end);
        b.removing = true;
        update(b, () => over(b));
      }
      changeType(type) {
        need(arguments, 1);
        type = `${type}`;
        if (type === '') throw new TypeError('the type is empty');
        const b = this.#b;
        usable(b);
        if (!supported(type)) throw new DOMException(`media of the type '${type}' cannot be played`, 'NotSupportedError');
        reopen(b.m);
        if (order(b.m, RETYPE, b.id, type) !== true) {
          throw new DOMException('the new type has other tracks', 'NotSupportedError');
        }
        b.generated = generated(type);
        if (b.generated) b.mode = 'sequence';
      }
    }
    defineHandlers([MediaSource.prototype], ['sourceopen', 'sourceended', 'sourceclose']);
    defineHandlers([SourceBuffer.prototype], ['updatestart', 'update', 'updateend', 'error', 'abort']);
    defineHandlers([SourceBufferList.prototype], ['addsourcebuffer', 'removesourcebuffer']);
    for (const cls of each([MediaSource, MediaSourceHandle, SourceBuffer, SourceBufferList])) tag(cls);
    return { MediaSource, MediaSourceHandle, SourceBuffer, SourceBufferList };
  });
