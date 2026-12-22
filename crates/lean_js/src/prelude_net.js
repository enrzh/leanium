
  // ===== prelude_net.js: URL, encodings, binary data, fetch, messaging =====

  // ----- URL -----

  const decodeForm = (s) => {
    s = s.replace(/\+/g, ' ');
    if (!s.includes('%')) return s;
    try {
      return decodeURIComponent(s);
    } catch {
      // Malformed escapes stay; bytes that are not UTF-8 become U+FFFD.
      return s.replace(/(?:%[0-9a-f]{2})+/gi, (run) => native.decode(
        Uint8Array.from(run.slice(1).split('%'), (h) => parseInt(h, 16)), 0, false));
    }
  };
  const encodeForm = (s) => encodeURIComponent(s.toWellFormed())
    .replace(/%20/g, '+').replace(/[!'()~]/g, (c) => `%${c.charCodeAt(0).toString(16).toUpperCase()}`);
  class URLSearchParams {
    #list = []; #changed = null;
    constructor(init = '') {
      if (typeof init === 'object' && init !== null) {
        if (typeof init[Symbol.iterator] === 'function') {
          for (const pair of init) {
            const [k, v, ...rest] = pair;
            if (v === undefined || rest.length) throw new TypeError('each pair must be a name and a value');
            this.#list.push([`${k}`, `${v}`]);
          }
        } else for (const k of Object.keys(init)) this.#list.push([k, `${init[k]}`]);
      } else this.#parse(`${init}`);
    }
    #parse(text) {
      this.#list = text.replace(/^\?/, '').split('&').filter(Boolean).map((part) => {
        const at = part.indexOf('=');
        return at < 0 ? [decodeForm(part), ''] : [decodeForm(part.slice(0, at)), decodeForm(part.slice(at + 1))];
      });
    }
    static {
      internals.bindParams = (params, text, changed) => {
        params.#parse(text);
        params.#changed = changed;
      };
    }
    #touch() { this.#changed?.(this.toString()); }
    get size() { return this.#list.length; }
    append(k, v) { this.#list.push([`${k}`, `${v}`]); this.#touch(); }
    delete(k, v) {
      this.#list = this.#list.filter((p) => p[0] !== `${k}` || (v !== undefined && p[1] !== `${v}`));
      this.#touch();
    }
    get(k) { return this.#list.find((p) => p[0] === `${k}`)?.[1] ?? null; }
    getAll(k) { return this.#list.filter((p) => p[0] === `${k}`).map((p) => p[1]); }
    has(k, v) { return this.#list.some((p) => p[0] === `${k}` && (v === undefined || p[1] === `${v}`)); }
    set(k, v) {
      k = `${k}`;
      const first = this.#list.find((p) => p[0] === k);
      if (first) {
        first[1] = `${v}`;
        this.#list = this.#list.filter((p) => p[0] !== k || p === first);
      } else this.#list.push([k, `${v}`]);
      this.#touch();
    }
    sort() { this.#list.sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0)); this.#touch(); }
    forEach(f, self) { for (const [k, v] of this.#list) apply(f, self, [v, k, this]); }
    keys() { return this.#list.map((p) => p[0]).values(); }
    values() { return this.#list.map((p) => p[1]).values(); }
    entries() { return this.#list.map((p) => [...p]).values(); }
    [Symbol.iterator]() { return this.entries(); }
    toString() { return this.#list.map(([k, v]) => `${encodeForm(k)}=${encodeForm(v)}`).join('&'); }
  }
  tag(URLSearchParams);
  expose('URLSearchParams', URLSearchParams);

  const objectUrls = new Map();
  class URL {
    #parts; #params = null;
    constructor(url, base) {
      if (arguments.length === 0) throw new TypeError('1 argument required, but only 0 present');
      this.#parts = native.url(`${url}`, base === undefined ? undefined : `${base}`);
      if (this.#parts === null) throw new TypeError(`Failed to construct 'URL': Invalid URL`);
    }
    static canParse(url, base) { return native.url(`${url}`, base === undefined ? undefined : `${base}`) !== null; }
    static parse(url, base) { return URL.canParse(url, base) ? new URL(url, base) : null; }
    static createObjectURL(blob) {
      const url = `blob:${parts.origin}/${crypto.randomUUID()}`;
      objectUrls.set(url, blob);
      return url;
    }
    static revokeObjectURL(url) { objectUrls.delete(`${url}`); }
    static {
      internals.urlPart = (url, i) => url.#parts[i];
      internals.setUrlPart = (url, name, value) => {
        if (name === 'href') {
          const changed = native.url(value);
          if (changed === null) throw new TypeError('Invalid URL');
          url.#parts = changed;
        } else url.#parts = native.urlSet(url.#parts[0], name, value) ?? url.#parts;
        if (url.#params && (name === 'href' || name === 'search')) url.#bind();
      };
    }
    #bind() {
      internals.bindParams(this.#params, this.#parts[8], (text) => {
        this.#parts = native.urlSet(this.#parts[0], 'search', text) ?? this.#parts;
      });
    }
    get searchParams() {
      if (this.#params === null) {
        this.#params = new URLSearchParams();
        this.#bind();
      }
      return this.#params;
    }
    toString() { return this.#parts[0]; }
    toJSON() { return this.#parts[0]; }
  }
  URL_PARTS.forEach((name, i) => defineProperty(URL.prototype, name, {
    get() { return internals.urlPart(this, i); },
    set: name === 'origin' ? undefined : function set(v) { internals.setUrlPart(this, name, `${v}`); },
    enumerable: true,
    configurable: true,
  }));
  tag(URL);
  expose('URL', URL);
  expose('webkitURL', URL);

  // ----- encodings -----

  const bytesOf = (data) => {
    if (data === undefined) return new Uint8Array();
    if (ArrayBuffer.isView(data)) return new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
    return new Uint8Array(data);
  };
  const joinBytes = (chunks) => {
    const out = new Uint8Array(chunks.reduce((n, c) => n + c.length, 0));
    let at = 0;
    for (const c of chunks) {
      out.set(c, at);
      at += c.length;
    }
    return out;
  };
  class TextEncoder {
    get encoding() { return 'utf-8'; }
    encode(text = '') { return native.encode(`${text}`); }
    encodeInto(text, target) {
      let bytes = this.encode(text);
      let read = `${text}`.length;
      if (bytes.length > target.length) {
        // Cut at a character boundary.
        let end = target.length;
        while (end > 0 && (bytes[end] & 0xc0) === 0x80) end--;
        bytes = bytes.subarray(0, end);
        read = native.decode(bytes, 0, false).length;
      }
      target.set(bytes);
      return { read, written: bytes.length };
    }
  }
  tag(TextEncoder);
  expose('TextEncoder', TextEncoder);
  const labels = {
    'utf-8': 0, utf8: 0, 'unicode-1-1-utf-8': 0, 'utf-16le': 1, 'utf-16': 1,
    'windows-1252': 2, 'iso-8859-1': 2, latin1: 2, ascii: 2, 'us-ascii': 2,
  };
  class TextDecoder {
    #kind; #fatal; #ignoreBom; #rest = new Uint8Array(); #started = false;
    constructor(label = 'utf-8', options) {
      this.#kind = labels[`${label}`.trim().toLowerCase()];
      if (this.#kind === undefined) throw new RangeError(`the encoding '${label}' is not supported`);
      this.#fatal = !!options?.fatal;
      this.#ignoreBom = !!options?.ignoreBOM;
    }
    get encoding() { return ['utf-8', 'utf-16le', 'windows-1252'][this.#kind]; }
    get fatal() { return this.#fatal; }
    get ignoreBOM() { return this.#ignoreBom; }
    decode(data, options) {
      let bytes = bytesOf(data);
      if (this.#rest.length) bytes = joinBytes([this.#rest, bytes]);
      let end = bytes.length;
      if (options?.stream) {
        if (this.#kind === 1) end -= end % 2;
        if (this.#kind === 0) {
          // Hold back a sequence that the next chunk may complete.
          let lead = end - 1;
          while (lead >= 0 && end - lead < 4 && (bytes[lead] & 0xc0) === 0x80) lead--;
          const b = bytes[lead] ?? 0;
          const need = b >= 0xf0 ? 4 : b >= 0xe0 ? 3 : b >= 0xc0 ? 2 : 1;
          if (need > end - lead) end = lead;
        }
      }
      this.#rest = bytes.slice(end);
      let text = native.decode(bytes.subarray(0, end), this.#kind, this.#fatal);
      if (text === null) throw new TypeError('The encoded data was not valid.');
      if (!this.#started && !this.#ignoreBom && text.charCodeAt(0) === 0xfeff) text = text.slice(1);
      this.#started = !!options?.stream && (this.#started || text !== '');
      return text;
    }
  }
  tag(TextDecoder);
  expose('TextDecoder', TextDecoder);
  expose('atob', (text) => native.atob(`${text}`));
  expose('btoa', (text) => native.btoa(`${text}`));

  class Crypto {
    constructor(key) { guard(key); }
    getRandomValues(array) {
      if (!ArrayBuffer.isView(array)) throw new TypeError("parameter 1 is not of type 'ArrayBufferView'");
      if (array.byteLength > 65536) throw new DOMException('too many bytes requested', 'QuotaExceededError');
      bytesOf(array).set(native.random(array.byteLength));
      return array;
    }
    randomUUID() {
      const b = native.random(16);
      b[6] = (b[6] & 0x0f) | 0x40;
      b[8] = (b[8] & 0x3f) | 0x80;
      const hex = Array.from(b, (x) => x.toString(16).padStart(2, '0')).join('');
      return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
    }
  }
  tag(Crypto);
  expose('Crypto', Crypto);
  const crypto = new Crypto(only);
  expose('crypto', crypto);

  // ----- structuredClone -----

  const structuredClone = (value) => {
    const seen = new Map();
    const refuse = (v) => { throw new DOMException(`${typeof v === 'object' ? tagOf(v) : String(v)} could not be cloned.`, 'DataCloneError'); };
    const tagOf = (v) => Object.prototype.toString.call(v).slice(8, -1);
    const copy = (v) => {
      if (typeof v === 'function' || typeof v === 'symbol') refuse(v);
      if (typeof v !== 'object' || v === null) return v;
      if (seen.has(v)) return seen.get(v);
      const keep = (c) => { seen.set(v, c); return c; };
      if (v instanceof EventTarget || v instanceof Promise || v instanceof WeakMap || v instanceof WeakSet) refuse(v);
      if (Array.isArray(v)) {
        const c = keep(new Array(v.length));
        for (const k of Object.keys(v)) c[k] = copy(v[k]);
        return c;
      }
      if (v instanceof Date) return keep(new Date(v.getTime()));
      if (v instanceof RegExp) return keep(new RegExp(v.source, v.flags));
      if (v instanceof Map) {
        const c = keep(new Map());
        for (const [k, x] of [...v]) c.set(copy(k), copy(x));
        return c;
      }
      if (v instanceof Set) {
        const c = keep(new Set());
        for (const x of [...v]) c.add(copy(x));
        return c;
      }
      if (v instanceof ArrayBuffer) return keep(v.slice(0));
      if (ArrayBuffer.isView(v)) {
        const buffer = copy(v.buffer);
        return keep(new v.constructor(buffer, v.byteOffset, v.length ?? v.byteLength));
      }
      if (v instanceof Blob) return v;
      if (v instanceof Error) {
        const make = { EvalError, RangeError, ReferenceError, SyntaxError, TypeError, URIError }[v.name] ?? Error;
        const c = keep(new make(v.message));
        defineProperty(c, 'stack', { value: v.stack, configurable: true, writable: true });
        if ('cause' in v) c.cause = copy(v.cause);
        return c;
      }
      if (v instanceof Number || v instanceof String || v instanceof Boolean) return keep(Object(v.valueOf()));
      const c = keep({});
      for (const k of Object.keys(v)) c[k] = copy(v[k]);
      return c;
    };
    return copy(value);
  };
  expose('structuredClone', structuredClone);

  // ----- blobs and forms -----

  class Blob {
    #bytes; #type;
    constructor(chunks = [], options) {
      this.#bytes = joinBytes([...chunks].map((c) => (c instanceof Blob ? c.#bytes
        : ArrayBuffer.isView(c) || c instanceof ArrayBuffer ? bytesOf(c) : native.encode(`${c}`))));
      this.#type = `${options?.type ?? ''}`.toLowerCase();
    }
    static { internals.blobBytes = (b) => b.#bytes; }
    get size() { return this.#bytes.length; }
    get type() { return this.#type; }
    slice(start = 0, end = this.size, type = '') { return new Blob([this.#bytes.slice(start, end)], { type }); }
    async text() { return native.decode(this.#bytes, 0, false); }
    async arrayBuffer() { return this.#bytes.slice().buffer; }
    async bytes() { return this.#bytes.slice(); }
    stream() { return byteStream(this.#bytes); }
  }
  tag(Blob);
  expose('Blob', Blob);
  class File extends Blob {
    #name; #modified;
    constructor(chunks, name, options) {
      super(chunks, options);
      this.#name = `${name}`;
      this.#modified = options?.lastModified ?? Date.now();
    }
    get name() { return this.#name; }
    get lastModified() { return this.#modified; }
  }
  tag(File);
  expose('File', File);
  lazy('FileReader', () => {
    const base64 = (bytes) => {
      let text = '';
      for (let i = 0; i < bytes.length; i += 4096) text += String.fromCharCode(...bytes.subarray(i, i + 4096));
      return native.btoa(text);
    };
    class FileReader extends EventTarget {
      readyState = 0; result = null; error = null;
      #read(blob, convert) {
        this.readyState = 1;
        later(() => {
          this.readyState = 2;
          this.result = convert(internals.blobBytes(blob));
          for (const type of ['load', 'loadend']) dispatch(this, new window.ProgressEvent(type, { loaded: blob.size, total: blob.size }), true);
        });
      }
      readAsText(blob) { this.#read(blob, (b) => native.decode(b, 0, false)); }
      readAsArrayBuffer(blob) { this.#read(blob, (b) => b.slice().buffer); }
      readAsDataURL(blob) { this.#read(blob, (b) => `data:${blob.type || 'application/octet-stream'};base64,${base64(b)}`); }
      abort() {}
    }
    tag(FileReader);
    defineHandlers([FileReader.prototype], ['load', 'loadstart', 'loadend', 'progress', 'error', 'abort']);
    return FileReader;
  });
  class FormData {
    #list = [];
    constructor(form, submitter) {
      if (form === undefined) return;
      for (const e of form.elements) {
        if (!e.name || e.disabled || /^(button|fieldset|object|output)$/.test(e.localName)) continue;
        if (e.localName === 'select') for (const o of e.selectedOptions) this.append(e.name, o.value);
        else if (e.localName === 'input') {
          if (/^(submit|button|reset|image|file)$/.test(e.type)) continue;
          if (/^(checkbox|radio)$/.test(e.type) && !e.checked) continue;
          this.append(e.name, e.value);
        } else this.append(e.name, e.value);
      }
      if (submitter?.name) this.append(submitter.name, submitter.value);
    }
    append(k, v, name) {
      this.#list.push([`${k}`, v instanceof Blob ? (v instanceof File && name === undefined ? v : new File([v], name ?? 'blob', { type: v.type })) : `${v}`]);
    }
    set(k, v, name) {
      const at = this.#list.findIndex((p) => p[0] === `${k}`);
      this.delete(k);
      this.append(k, v, name);
      if (at >= 0) this.#list.splice(at, 0, this.#list.pop());
    }
    delete(k) { this.#list = this.#list.filter((p) => p[0] !== `${k}`); }
    get(k) { return this.#list.find((p) => p[0] === `${k}`)?.[1] ?? null; }
    getAll(k) { return this.#list.filter((p) => p[0] === `${k}`).map((p) => p[1]); }
    has(k) { return this.#list.some((p) => p[0] === `${k}`); }
    forEach(f, self) { for (const [k, v] of this) apply(f, self, [v, k, this]); }
    keys() { return this.#list.map((p) => p[0]).values(); }
    values() { return this.#list.map((p) => p[1]).values(); }
    entries() { return this.#list.map((p) => [...p]).values(); }
    [Symbol.iterator]() { return this.entries(); }
  }
  tag(FormData);
  expose('FormData', FormData);

  // ----- streams -----
  // Enough for code that produces or consumes chunks; queues have no limits.

  class ReadableStream {
    #queue = []; #waiting = []; #state = 'open'; #error; #source; #controller; #pulling = false;
    #reader = null; #closed = Promise.withResolvers(); #started;
    constructor(source = {}) {
      this.#source = source;
      this.#closed.promise.catch(() => {});
      const controller = {
        enqueue: (chunk) => {
          if (this.#state !== 'open') throw new TypeError('the stream is closed');
          const w = this.#waiting.shift();
          if (w) w.resolve({ value: chunk, done: false });
          else this.#queue.push(chunk);
        },
        close: () => {
          if (this.#state !== 'open') throw new TypeError('the stream is closed');
          this.#state = 'closing';
          this.#drain();
        },
        error: (e) => {
          if (this.#state === 'closed') return;
          this.#state = 'errored';
          this.#error = e;
          this.#queue = [];
          for (const w of this.#waiting.splice(0)) w.reject(e);
          this.#closed.reject(e);
        },
        get desiredSize() { return 1; },
      };
      this.#controller = controller;
      const start = source.start?.(controller);
      this.#started = Promise.resolve(start).catch((e) => controller.error(e));
    }
    #drain() {
      if (this.#state === 'closing' && this.#queue.length === 0) {
        this.#state = 'closed';
        for (const w of this.#waiting.splice(0)) w.resolve({ value: undefined, done: true });
        this.#closed.resolve();
      }
    }
    async #pull() {
      if (this.#pulling || !this.#source.pull) return;
      this.#pulling = true;
      try {
        await this.#started;
        while (this.#waiting.length && this.#state === 'open') await this.#source.pull(this.#controller);
      } catch (e) {
        this.#controller.error(e);
      } finally {
        this.#pulling = false;
      }
    }
    get locked() { return this.#reader !== null; }
    getReader() {
      if (this.#reader) throw new TypeError('the stream is locked');
      const stream = this;
      const reader = this.#reader = {
        get closed() { return stream.#closed.promise; },
        read() {
          if (stream.#queue.length) {
            const value = stream.#queue.shift();
            stream.#drain();
            return Promise.resolve({ value, done: false });
          }
          if (stream.#state === 'closed') return Promise.resolve({ value: undefined, done: true });
          if (stream.#state === 'errored') return Promise.reject(stream.#error);
          const w = Promise.withResolvers();
          stream.#waiting.push(w);
          stream.#pull();
          return w.promise;
        },
        releaseLock() { if (stream.#reader === reader) stream.#reader = null; },
        cancel: (reason) => stream.#cancel(reason),
      };
      return reader;
    }
    async #cancel(reason) {
      if (this.#state === 'closed') return;
      this.#queue = [];
      this.#state = 'closing';
      this.#drain();
      await this.#source.cancel?.(reason);
    }
    cancel(reason) { return this.#cancel(reason); }
    tee() {
      const reader = this.getReader();
      const targets = [];
      let running = false;
      const pull = async () => {
        if (running) return;
        running = true;
        const { value, done } = await reader.read();
        running = false;
        for (const c of targets) if (done) c.close(); else c.enqueue(value);
      };
      const make = () => new ReadableStream({ start(c) { targets.push(c); }, pull });
      return [make(), make()];
    }
    async pipeTo(target) {
      const reader = this.getReader();
      const writer = target.getWriter();
      try {
        for (;;) {
          const { value, done } = await reader.read();
          if (done) break;
          await writer.write(value);
        }
        await writer.close();
      } catch (e) {
        await writer.abort(e);
        throw e;
      }
    }
    pipeThrough({ readable, writable }) {
      this.pipeTo(writable).catch(() => {});
      return readable;
    }
    async* [Symbol.asyncIterator]() {
      const reader = this.getReader();
      for (;;) {
        const { value, done } = await reader.read();
        if (done) return;
        yield value;
      }
    }
    static from(items) {
      const iterator = items[Symbol.asyncIterator]?.() ?? items[Symbol.iterator]();
      return new ReadableStream({
        async pull(c) {
          const { value, done } = await iterator.next();
          if (done) c.close(); else c.enqueue(value);
        },
      });
    }
  }
  tag(ReadableStream);
  expose('ReadableStream', ReadableStream);
  const byteStream = (bytes) => new ReadableStream({
    start(c) {
      if (bytes.length) c.enqueue(bytes);
      c.close();
    },
  });
  class WritableStream {
    #sink; #last; #controller; #writer = null;
    constructor(sink = {}) {
      this.#sink = sink;
      this.#controller = { error() {}, signal: new AbortController().signal };
      this.#last = Promise.resolve(sink.start?.(this.#controller));
    }
    get locked() { return this.#writer !== null; }
    getWriter() {
      const stream = this;
      const next = (f) => {
        const result = stream.#last.then(f);
        stream.#last = result.catch(() => {});
        return result;
      };
      const done = Promise.withResolvers();
      return (this.#writer = {
        ready: Promise.resolve(),
        closed: done.promise,
        desiredSize: 1,
        write: (chunk) => next(() => stream.#sink.write?.(chunk, stream.#controller)),
        close: () => next(() => stream.#sink.close?.(stream.#controller)).then(() => done.resolve()),
        abort: (reason) => next(() => stream.#sink.abort?.(reason)),
        releaseLock() { stream.#writer = null; },
      });
    }
    abort(reason) { return this.getWriter().abort(reason); }
    close() { return this.getWriter().close(); }
  }
  tag(WritableStream);
  expose('WritableStream', WritableStream);
  class TransformStream {
    constructor(transformer = {}) {
      let controller;
      this.readable = new ReadableStream({ start(c) { controller = c; } });
      const target = {
        enqueue: (chunk) => controller.enqueue(chunk),
        error: (e) => controller.error(e),
        terminate: () => controller.close(),
      };
      this.writable = new WritableStream({
        start: () => transformer.start?.(target),
        write: (chunk) => (transformer.transform ? transformer.transform(chunk, target) : target.enqueue(chunk)),
        async close() {
          await transformer.flush?.(target);
          controller.close();
        },
        abort: (e) => controller.error(e),
      });
    }
  }
  tag(TransformStream);
  expose('TransformStream', TransformStream);
  lazy('TextDecoderStream', () => class TextDecoderStream extends TransformStream {
    constructor(label, options) {
      const decoder = new TextDecoder(label, options);
      super({
        transform(chunk, c) {
          const text = decoder.decode(chunk, { stream: true });
          if (text) c.enqueue(text);
        },
        flush(c) {
          const text = decoder.decode();
          if (text) c.enqueue(text);
        },
      });
    }
  });
  lazy('TextEncoderStream', () => class TextEncoderStream extends TransformStream {
    constructor() { super({ transform(chunk, c) { c.enqueue(native.encode(`${chunk}`)); } }); }
  });

  // ----- fetch -----

  const pending = new Map();
  class Headers {
    #list = new Map(); #cookies = [];
    constructor(init) {
      if (!init) return;
      const pairs = typeof init[Symbol.iterator] === 'function' ? init : Object.entries(init);
      for (const [k, v] of pairs) this.append(k, v);
    }
    append(k, v) {
      k = `${k}`.toLowerCase();
      if (k === 'set-cookie') this.#cookies.push(`${v}`);
      const old = this.#list.get(k);
      this.#list.set(k, old === undefined ? `${v}`.trim() : `${old}, ${`${v}`.trim()}`);
    }
    set(k, v) { this.#list.set(`${k}`.toLowerCase(), `${v}`.trim()); }
    get(k) { return this.#list.get(`${k}`.toLowerCase()) ?? null; }
    getSetCookie() { return [...this.#cookies]; }
    has(k) { return this.#list.has(`${k}`.toLowerCase()); }
    delete(k) { this.#list.delete(`${k}`.toLowerCase()); }
    forEach(f, self) { for (const [k, v] of this) apply(f, self, [v, k, this]); }
    keys() { return [...this].map((p) => p[0]).values(); }
    values() { return [...this].map((p) => p[1]).values(); }
    entries() { return [...this.#list].sort((a, b) => (a[0] < b[0] ? -1 : 1)).values(); }
    [Symbol.iterator]() { return this.entries(); }
  }
  tag(Headers);
  expose('Headers', Headers);

  // A request or response body: bytes, a stream, or null, with its type.
  const makeBody = (body) => {
    if (body === undefined || body === null) return { bytes: null, type: null };
    if (body instanceof ReadableStream) return { stream: body, type: null };
    if (body instanceof Blob) return { bytes: internals.blobBytes(body), type: body.type || null };
    if (body instanceof ArrayBuffer || ArrayBuffer.isView(body)) return { bytes: bytesOf(body).slice(), type: null };
    if (body instanceof URLSearchParams) {
      return { bytes: native.encode(body.toString()), type: 'application/x-www-form-urlencoded;charset=UTF-8' };
    }
    if (body instanceof FormData) {
      const boundary = `----formdata-${crypto.randomUUID()}`;
      const quote = (s) => s.replace(/\r\n|\r|\n/g, '%0D%0A').replace(/"/g, '%22');
      const chunks = [];
      for (const [k, v] of body) {
        const file = v instanceof File;
        chunks.push(native.encode(`--${boundary}\r\nContent-Disposition: form-data; name="${quote(k)}"${
          file ? `; filename="${quote(v.name)}"\r\nContent-Type: ${v.type || 'application/octet-stream'}` : ''}\r\n\r\n`),
        file ? internals.blobBytes(v) : native.encode(v), native.encode('\r\n'));
      }
      chunks.push(native.encode(`--${boundary}--\r\n`));
      return { bytes: joinBytes(chunks), type: `multipart/form-data; boundary=${boundary}` };
    }
    return { bytes: native.encode(`${body}`), type: 'text/plain;charset=UTF-8' };
  };
  class Body {
    #body; #used = false;
    constructor(key, body) { guard(key); this.#body = body; }
    static {
      internals.bodyOf = (b) => b.#body;
      internals.cloneBody = (b) => {
        if (b.#used) throw new TypeError('body stream already read');
        const body = b.#body;
        if (!body.stream) return body;
        const [one, two] = body.stream.tee();
        body.stream = one;
        return { stream: two, type: body.type };
      };
    }
    get bodyUsed() { return this.#used; }
    get body() {
      const b = this.#body;
      if (!b.stream && b.bytes === null) return null;
      return (b.stream ??= byteStream(b.bytes));
    }
    async #take() {
      if (this.#used || this.#body.stream?.locked) throw new TypeError('body stream already read');
      const b = this.#body;
      if (b.bytes === null) return new Uint8Array();
      this.#used = true;
      if (!b.stream) return b.bytes;
      const chunks = [];
      for await (const chunk of b.stream) chunks.push(bytesOf(chunk));
      return joinBytes(chunks);
    }
    async text() { return native.decode(await this.#take(), 0, false).replace(/^\uFEFF/, ''); }
    async json() { return JSON.parse(await this.text()); }
    async arrayBuffer() { return (await this.#take()).slice().buffer; }
    async bytes() { return (await this.#take()).slice(); }
    async blob() { return new Blob([await this.#take()], { type: this.headers.get('content-type') ?? '' }); }
    async formData() {
      const text = await this.text();
      const data = new FormData();
      for (const [k, v] of new URLSearchParams(text)) data.append(k, v);
      return data;
    }
  }
  class Request extends Body {
    #url; #method; #headers; #init;
    constructor(input, init = {}) {
      const from = input instanceof Request ? input : null;
      const method = `${init.method ?? from?.method ?? 'GET'}`;
      const body = init.body === undefined && from ? internals.cloneBody(from) : makeBody(init.body);
      super(only, body);
      const url = from ? from.url : native.resolve(`${input}`);
      if (url === null) throw new TypeError(`Failed to parse URL from ${input}`);
      this.#url = url;
      this.#method = /^(get|head|post|put|delete|options)$/i.test(method) ? method.toUpperCase() : method;
      if ((this.#method === 'GET' || this.#method === 'HEAD') && init.body) {
        throw new TypeError('Request with GET/HEAD method cannot have body.');
      }
      this.#headers = new Headers(init.headers ?? from?.headers);
      if (body.type && !this.#headers.has('content-type')) this.#headers.set('content-type', body.type);
      this.#init = { ...(from ? from.#init : {}), ...init };
    }
    get url() { return this.#url; }
    get method() { return this.#method; }
    get headers() { return this.#headers; }
    get signal() { return this.#init.signal ?? (this.#init.signal = new AbortController().signal); }
    get mode() { return this.#init.mode ?? 'cors'; }
    get credentials() { return this.#init.credentials ?? 'same-origin'; }
    get cache() { return this.#init.cache ?? 'default'; }
    get redirect() { return this.#init.redirect ?? 'follow'; }
    get referrer() { return this.#init.referrer ?? 'about:client'; }
    get integrity() { return this.#init.integrity ?? ''; }
    get keepalive() { return !!this.#init.keepalive; }
    get destination() { return ''; }
    clone() { return new Request(this); }
  }
  tag(Request);
  expose('Request', Request);
  class Response extends Body {
    #init; #headers;
    constructor(body, init = {}) {
      const made = init.made ?? makeBody(body);
      super(only, made);
      this.#init = init;
      if (init.status !== undefined && init.type === undefined && !(init.status >= 200 && init.status < 600)) {
        throw new RangeError('the status is out of range');
      }
      this.#headers = init.headers instanceof Headers && init.made ? init.headers : new Headers(init.headers);
      if (made.type && !this.#headers.has('content-type')) this.#headers.set('content-type', made.type);
    }
    static {
      internals.received = (status, url, headers, bytes, redirected = false) =>
        new Response(null, { made: { bytes, type: null }, status, url, headers, type: 'basic', redirected });
    }
    get status() { return this.#init.status ?? 200; }
    get statusText() { return `${this.#init.statusText ?? ''}`; }
    get ok() { return this.status >= 200 && this.status < 300; }
    get url() { return this.#init.made ? this.#init.url : ''; }
    get type() { return this.#init.made ? this.#init.type : 'default'; }
    get redirected() { return this.#init.redirected ?? false; }
    get headers() { return this.#headers; }
    clone() {
      const made = internals.cloneBody(this);
      return new Response(null, { ...this.#init, made, headers: new Headers(this.#headers) });
    }
    static json(data, init = {}) {
      const headers = new Headers(init.headers);
      if (!headers.has('content-type')) headers.set('content-type', 'application/json');
      return new Response(JSON.stringify(data), { ...init, headers });
    }
    static error() { return internals.received(0, '', new Headers(), null); }
    static redirect(url, status = 302) { return new Response(null, { status, headers: { location: native.resolve(url) } }); }
  }
  tag(Response);
  expose('Response', Response);

  // Bodies go to the network as text; other bytes are not carried yet.
  const send = (url, method, headers, bytes, callbacks) => {
    const blob = objectUrls.get(url);
    if (blob !== undefined) {
      const h = new Headers({ 'content-type': blob.type, 'content-length': blob.size });
      later(() => callbacks.done(200, url, h, internals.blobBytes(blob)));
      return null;
    }
    const id = native.fetch(url, method, [...headers].flat(), bytes === null ? null : native.decode(bytes, 0, false));
    if (typeof id === 'string') queueMicrotask(() => callbacks.failed(id));
    else pending.set(id, callbacks);
    return id;
  };
  const fetchDone = (id, error, status, url, headers, body) => {
    const callbacks = pending.get(id);
    if (callbacks === undefined) return;
    pending.delete(id);
    if (error !== null) return callbacks.failed(error);
    const h = new Headers();
    for (let i = 0; i < headers.length; i += 2) h.append(headers[i], headers[i + 1]);
    callbacks.done(status, url, h, body ?? new Uint8Array());
  };
  const fetch = async (input, init) => {
    const request = new Request(input, init);
    const signal = init?.signal ?? (input instanceof Request ? input.signal : null);
    if (signal?.aborted) throw signal.reason;
    const body = internals.bodyOf(request);
    const bytes = body.stream ? await request.bytes() : body.bytes;
    return new Promise((resolve, reject) => {
      const id = send(request.url, request.method, request.headers, bytes, {
        done: (status, url, headers, data) =>
          resolve(internals.received(status, url, headers, data, url !== request.url)),
        failed: (why) => reject(new TypeError(`Failed to fetch: ${why}`)),
      });
      signal?.addEventListener('abort', () => {
        pending.delete(id);
        reject(signal.reason);
      }, { once: true });
    });
  };

  // ----- XMLHttpRequest -----

  class XMLHttpRequestEventTarget extends EventTarget {}
  defineHandlers([XMLHttpRequestEventTarget.prototype],
    ['loadstart', 'progress', 'abort', 'error', 'load', 'timeout', 'loadend']);
  class XMLHttpRequestUpload extends XMLHttpRequestEventTarget {}
  class XMLHttpRequest extends XMLHttpRequestEventTarget {
    #state = 0; #method; #url; #async = true; #headers; #run = 0; #timer = 0; #type = '';
    #status = 0; #finalUrl = ''; #received = null; #bytes = null; #cached; #mime = null;
    #upload = new XMLHttpRequestUpload();
    timeout = 0; withCredentials = false;
    get upload() { return this.#upload; }
    get readyState() { return this.#state; }
    get status() { return this.#status; }
    get statusText() { return this.#status === 200 ? 'OK' : ''; }
    get responseURL() { return this.#finalUrl; }
    get responseType() { return this.#type; }
    set responseType(v) {
      if (['', 'arraybuffer', 'blob', 'document', 'json', 'text'].includes(v)) this.#type = v;
    }
    #event(type, loaded = 0) {
      const event = type === 'readystatechange' ? new Event(type)
        : new window.ProgressEvent(type, { lengthComputable: loaded > 0, loaded, total: loaded });
      dispatch(this, event, true);
    }
    #to(state) {
      this.#state = state;
      this.#event('readystatechange');
    }
    open(method, url, async = true) {
      const resolved = native.resolve(`${url}`);
      if (resolved === null) throw new DOMException('the URL is invalid', 'SyntaxError');
      this.#run++;
      this.#method = `${method}`.toUpperCase();
      this.#url = resolved;
      this.#async = !!async;
      this.#headers = new Headers();
      this.#received = this.#bytes = null;
      this.#status = 0;
      this.#to(1);
    }
    setRequestHeader(k, v) {
      if (this.#state !== 1) throw new DOMException('the request is not open', 'InvalidStateError');
      this.#headers.append(k, v);
    }
    overrideMimeType(mime) { this.#mime = `${mime}`; }
    send(data = null) {
      if (this.#state !== 1) throw new DOMException('the request is not open', 'InvalidStateError');
      if (!this.#async) {
        native.log(3, 'synchronous XMLHttpRequest is not supported');
        throw new DOMException('synchronous requests are not supported', 'NetworkError');
      }
      const run = ++this.#run;
      const body = makeBody(this.#method === 'GET' || this.#method === 'HEAD' ? null : data);
      if (body.type && !this.#headers.has('content-type')) this.#headers.set('content-type', body.type);
      this.#event('loadstart');
      if (this.timeout > 0) this.#timer = setTimeout(() => run === this.#run && this.#fail('timeout'), this.timeout);
      send(this.#url, this.#method, this.#headers, body.bytes, {
        done: (status, url, headers, bytes) => {
          if (run !== this.#run) return;
          clearTimeout(this.#timer);
          this.#status = status;
          this.#finalUrl = url;
          this.#received = headers;
          this.#to(2);
          this.#bytes = bytes;
          this.#cached = undefined;
          this.#to(3);
          this.#event('progress', bytes.length);
          this.#to(4);
          this.#event('load', bytes.length);
          this.#event('loadend', bytes.length);
        },
        failed: () => run === this.#run && this.#fail('error'),
      });
    }
    #fail(type) {
      this.#run++;
      clearTimeout(this.#timer);
      this.#status = 0;
      this.#bytes = null;
      this.#to(4);
      this.#event(type);
      this.#event('loadend');
    }
    abort() {
      const running = this.#state === 2 || this.#state === 3 || (this.#state === 1 && this.#run > 0);
      if (running) this.#fail('abort');
      this.#state = 0;
    }
    getResponseHeader(k) { return this.#received?.get(k) ?? null; }
    getAllResponseHeaders() {
      return this.#received ? [...this.#received].map(([k, v]) => `${k}: ${v}\r\n`).join('') : '';
    }
    get responseText() {
      if (this.#type !== '' && this.#type !== 'text') throw new DOMException('the response is not text', 'InvalidStateError');
      return this.#bytes ? (this.#cached ??= native.decode(this.#bytes, 0, false)) : '';
    }
    get responseXML() { return null; }
    get response() {
      if (this.#type === '' || this.#type === 'text') return this.responseText;
      if (this.#state !== 4 || !this.#bytes) return null;
      if (this.#cached === undefined) {
        const text = () => native.decode(this.#bytes, 0, false);
        const mime = this.#mime ?? this.#received.get('content-type') ?? '';
        if (this.#type === 'arraybuffer') this.#cached = this.#bytes.slice().buffer;
        else if (this.#type === 'blob') this.#cached = new Blob([this.#bytes], { type: mime });
        else if (this.#type === 'document') this.#cached = inertDocument(text(), 'text/html');
        else {
          try {
            this.#cached = JSON.parse(text());
          } catch {
            this.#cached = null;
          }
        }
      }
      return this.#cached;
    }
  }
  defineHandlers([XMLHttpRequest.prototype], ['readystatechange']);
  ['UNSENT', 'OPENED', 'HEADERS_RECEIVED', 'LOADING', 'DONE'].forEach((name, value) => {
    for (const target of [XMLHttpRequest, XMLHttpRequest.prototype]) defineProperty(target, name, { value, enumerable: true });
  });
  tag(XMLHttpRequestEventTarget);
  tag(XMLHttpRequestUpload);
  tag(XMLHttpRequest);
  expose('XMLHttpRequestEventTarget', XMLHttpRequestEventTarget);
  expose('XMLHttpRequestUpload', XMLHttpRequestUpload);
  expose('XMLHttpRequest', XMLHttpRequest);

  // ----- messaging -----

  class MessagePort extends EventTarget {
    #other = null; #open = true;
    constructor(key) { guard(key); super(); }
    static { internals.join = (a, b) => { a.#other = b; b.#other = a; }; }
    postMessage(data) {
      const to = this.#other;
      if (!to) return;
      data = structuredClone(data);
      later(() => { if (to.#open) dispatch(to, new window.MessageEvent('message', { data }), true); });
    }
    start() {}
    close() { this.#open = false; }
  }
  defineHandlers([MessagePort.prototype], ['message', 'messageerror']);
  tag(MessagePort);
  expose('MessagePort', MessagePort);
  class MessageChannel {
    port1 = new MessagePort(only);
    port2 = new MessagePort(only);
    constructor() { internals.join(this.port1, this.port2); }
  }
  tag(MessageChannel);
  expose('MessageChannel', MessageChannel);
  lazy('BroadcastChannel', () => {
    // There is no other page to talk to.
    class BroadcastChannel extends EventTarget {
      constructor(name) { super(); this.name = `${name}`; }
      postMessage() {}
      close() {}
    }
    defineHandlers([BroadcastChannel.prototype], ['message', 'messageerror']);
    tag(BroadcastChannel);
    return BroadcastChannel;
  });
  // Connections that stay open are not supported: they fail at once, as if the
  // server could not be reached.
  for (const [name, states] of [['WebSocket', ['CONNECTING', 'OPEN', 'CLOSING', 'CLOSED']],
    ['EventSource', ['CONNECTING', 'OPEN', 'CLOSED']]]) {
    lazy(name, () => {
      const cls = {
        [name]: class extends EventTarget {
          readyState = 0; bufferedAmount = 0; protocol = ''; extensions = ''; binaryType = 'blob';
          constructor(url) {
            super();
            this.url = native.resolve(`${url}`) ?? `${url}`;
            later(() => {
              if (this.readyState !== 0) return;
              this.close();
              dispatch(this, new Event('error'), true);
              if (name === 'WebSocket') dispatch(this, new window.CloseEvent('close', { code: 1006 }), true);
            });
          }
          send() { if (this.readyState === 0) throw new DOMException('still connecting', 'InvalidStateError'); }
          close() { this.readyState = states.length - 1; }
        },
      }[name];
      states.forEach((s, value) => {
        for (const target of [cls, cls.prototype]) defineProperty(target, s, { value, enumerable: true });
      });
      defineHandlers([cls.prototype], ['open', 'message', 'error', 'close']);
      tag(cls, name);
      return cls;
    });
  }
