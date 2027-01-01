
  // ===== prelude_net.js: URL, encodings, binary data, fetch =====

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
  section('URLSearchParams', () => {
    // Strings without lone surrogates.
    const text = (v) => `${v}`.toWellFormed();
    const need = (args, n) => {
      if (args.length < n) throw new TypeError(`${n} argument${n > 1 ? 's' : ''} required, but only ${args.length} present`);
    };
    const decodePart = (v) => decodeForm(v).toWellFormed();
    class URLSearchParams {
      // Its pairs change in place, as iterators follow them.
      #list = []; #changed = null;
      constructor(init = '') {
        if ((typeof init === 'object' && init !== null) || typeof init === 'function') {
          const iterate = init[Symbol.iterator];
          if (iterate !== undefined && iterate !== null) {
            if (typeof iterate !== 'function') throw new TypeError('the value cannot be iterated');
            for (const pair of each(pageSequence(init, iterate))) {
              if ((typeof pair !== 'object' && typeof pair !== 'function') || pair === null) throw new TypeError('each pair must be a sequence');
              const items = [...each(pageSequence(pair))];
              if (items.length !== 2) throw new TypeError('each pair must be a name and a value');
              listPush(this.#list, [text(items[0]), text(items[1])]);
            }
          } else {
            const seen = new Map();
            for (const k of each(Reflect.ownKeys(init))) {
              if (getOwnPropertyDescriptor(init, k)?.enumerable) seen.set(text(k), text(init[k]));
            }
            this.#list = [...each(seen)];
          }
        } else this.#parse(text(init));
      }
      #parse(from) {
        const parts = from.replace(/^\?/, '').split('&');
        const list = this.#list;
        list.length = 0;
        for (let i = 0; i < parts.length; i++) {
          const part = parts[i];
          if (part === '') continue;
          const at = part.indexOf('=');
          listPush(list, at < 0 ? [decodePart(part), ''] : [decodePart(part.slice(0, at)), decodePart(part.slice(at + 1))]);
        }
      }
      #fill(pairs) {
        const list = this.#list;
        list.length = 0;
        for (let i = 0; i < pairs.length; i++) listPush(list, pairs[i]);
      }
      static {
        internals.bindParams = (params, from, changed) => {
          params.#parse(from);
          params.#changed = changed;
        };
      }
      #touch() { this.#changed?.(this.toString()); }
      get size() { return this.#list.length; }
      append(name, value) { need(arguments, 2); listPush(this.#list, [text(name), text(value)]); this.#touch(); }
      delete(name, value = undefined) {
        need(arguments, 1);
        name = text(name);
        if (value !== undefined) value = text(value);
        this.#fill(listFilter(this.#list, (p) => p[0] !== name || (value !== undefined && p[1] !== value)));
        this.#touch();
      }
      get(name) { need(arguments, 1); name = text(name); return listFind(this.#list, (p) => p[0] === name)?.[1] ?? null; }
      getAll(name) { need(arguments, 1); name = text(name); return listMap(listFilter(this.#list, (p) => p[0] === name), (p) => p[1]); }
      has(name, value = undefined) {
        need(arguments, 1);
        name = text(name);
        if (value !== undefined) value = text(value);
        return listSome(this.#list, (p) => p[0] === name && (value === undefined || p[1] === value));
      }
      set(name, value) {
        need(arguments, 2);
        name = text(name);
        value = text(value);
        const first = listFind(this.#list, (p) => p[0] === name);
        if (first) {
          first[1] = value;
          this.#fill(listFilter(this.#list, (p) => p[0] !== name || p === first));
        } else listPush(this.#list, [name, value]);
        this.#touch();
      }
      sort() { listSort(this.#list, (a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0)); this.#touch(); }
      forEach(f, self = undefined) {
        if (typeof f !== 'function') throw new TypeError('the callback is not a function');
        for (let i = 0; i < this.#list.length; i++) apply(f, self, [this.#list[i][1], this.#list[i][0], this]);
      }
      // The iterators of arrays follow a list that changes as these have to.
      keys() { return iterator(this.#list, (p) => p[0]); }
      values() { return iterator(this.#list, (p) => p[1]); }
      entries() { return iterator(this.#list, (p) => [p[0], p[1]]); }
      toString() { return listMap(this.#list, ({ 0: k, 1: v }) => `${encodeForm(k)}=${encodeForm(v)}`).join('&'); }
    }
    const next = getPrototypeOf([].values()).next;
    const steps = new WeakMap();
    const iteratorPrototype = create(getPrototypeOf(getPrototypeOf([].values())), {
      next: {
        value: function next() {
          const step = steps.get(this);
          if (!step) throw new TypeError('Illegal invocation');
          return step();
        },
        writable: true,
        enumerable: true,
        configurable: true,
      },
      [Symbol.toStringTag]: { value: 'URLSearchParams Iterator', configurable: true },
    });
    const iterator = (list, part) => {
      const inner = list.values();
      const outer = create(iteratorPrototype);
      steps.set(outer, () => {
        const { done, value } = apply(next, inner, []);
        return { value: done ? undefined : part(value), done };
      });
      return outer;
    };
    defineProperty(URLSearchParams.prototype, Symbol.iterator, {
      value: URLSearchParams.prototype.entries, writable: true, configurable: true,
    });
    tag(URLSearchParams);
    return { URLSearchParams };
  });

  // Not with methods of a page: a URL it could choose would stand for one
  // that has been admitted.
  const newUuid = () => {
    const bytes = rare(8).random(16);
    let out = '';
    for (let i = 0; i < 16; i++) {
      const b = i === 6 ? (bytes[i] & 0x0f) | 0x40 : i === 8 ? (bytes[i] & 0x3f) | 0x80 : bytes[i];
      out += (i === 4 || i === 6 || i === 8 || i === 10 ? '-' : '') + '0123456789abcdef'[b >> 4] + '0123456789abcdef'[b & 15];
    }
    return out;
  };
  const objectUrls = new Map();
  // The workers that made some of them.
  const blobOwners = new Map();
  // Blobs of links that script has clicked, until the host follows these, once the
  // script is done: it may have taken the URL back by then.
  const heldBlobs = new Map();
  let lastHeld = 0;
  const holdBlob = (url, target) => {
    const known = beforeHash(url), blob = objectUrls.get(known);
    if (!internals.isBlob(blob)) return;
    // Nothing that is parsed as a URL looks like this.
    const key = `blob:\n${++lastHeld}`;
    if (tellHost('held', key, internals.blobSize(blob), target)) {
      heldBlobs.set(key, { __proto__: null, blob, owner: blobOwners.get(known) });
    }
  };
  const forgetBlob = (url) => blobOwners.delete(url) && objectUrls.delete(url);
  section('URL webkitURL', () => {
    class URL {
      #parts; #params = null;
      constructor(url, base = undefined) {
        if (arguments.length === 0) throw new TypeError('1 argument required, but only 0 present');
        this.#parts = native.url(`${url}`, base === undefined ? undefined : `${base}`);
        if (this.#parts === null) throw new TypeError(`Failed to construct 'URL': Invalid URL`);
      }
      static canParse(url, base = undefined) {
        if (arguments.length === 0) throw new TypeError('1 argument required, but only 0 present');
        return native.url(`${url}`, base === undefined ? undefined : `${base}`) !== null;
      }
      static parse(url, base = undefined) {
        if (arguments.length === 0) throw new TypeError('1 argument required, but only 0 present');
        url = `${url}`;
        if (base !== undefined) base = `${base}`;
        return native.url(url, base) === null ? null : new URL(url, base);
      }
      static createObjectURL(blob) {
        const url = `blob:${ownOrigin}/${newUuid()}`;
        objectUrls.set(url, blob);
        // The page has to know it too, and forgets it when the worker ends.
        if (inWorker && internals.isBlob(blob)) rare(6).shareBlob(url, blob.type, internals.blobBytes(blob));
        return url;
      }
      static revokeObjectURL(url) {
        url = `${url}`;
        if (objectUrls.delete(url) && inWorker) rare(6).shareBlob(url);
      }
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
          this.#params = new (the('URLSearchParams'))();
          this.#bind();
        }
        return this.#params;
      }
      toString() { return this.#parts[0]; }
      toJSON() { return this.#parts[0]; }
    }
    // Let tag make these enumerable together with the class accessors so
    // they also work when borrowed from a same-origin frame.
    listEach(URL_PARTS, (name, i) => defineProperty(URL.prototype, name, {
      get() { return internals.urlPart(this, i); },
      set: name === 'origin' ? undefined : function set(v) { internals.setUrlPart(this, name, `${v}`); },
      configurable: true,
    }));
    tag(URL);
    return { URL, webkitURL: URL };
  });

  // ----- encodings -----

  const bytesOf = (data) => {
    if (data === undefined) return new Uint8Array();
    if (ArrayBuffer.isView(data)) return new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
    return new Uint8Array(data);
  };
  const joinBytes = (chunks) => {
    const out = new Uint8Array(listReduce(chunks, (n, c) => n + c.length, 0));
    let at = 0;
    for (const c of each(chunks)) {
      out.set(c, at);
      at += c.length;
    }
    return out;
  };
  section('TextEncoder TextDecoder', () => {
    class TextEncoder {
      get encoding() { return 'utf-8'; }
      encode(text = '') { return native.encode(`${text}`); }
      encodeInto(text, target) {
        need(arguments, 2);
        text = `${text}`;
        if (!ArrayBuffer.isView(target) || apply(typeOf, target, []) !== 'Uint8Array') throw new TypeError("parameter 2 is not of type 'Uint8Array'");
        let bytes = this.encode(text);
        let read = text.length;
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
    const typeOf = getOwnPropertyDescriptor(getPrototypeOf(Uint8Array.prototype), Symbol.toStringTag).get;
    tag(TextEncoder);
    class TextDecoder {
      // `part` is the number of the decoder that waits for more, or 0.
      #name; #fatal; #ignoreBom; #part = 0; #started = false;
      constructor(label = 'utf-8', options = undefined) {
        this.#name = label === 'utf-8' ? label : native.encodingOf(`${label}`);
        if (this.#name === null) throw new RangeError(`the encoding '${label}' is not supported`);
        this.#fatal = !!options?.fatal;
        this.#ignoreBom = !!options?.ignoreBOM;
      }
      get encoding() { return this.#name; }
      get fatal() { return this.#fatal; }
      get ignoreBOM() { return this.#ignoreBom; }
      decode(data = undefined, options = undefined) {
        const bytes = bytesOf(data);
        const more = !!options?.stream;
        const name = this.#name;
        const label = name === 'utf-8' ? 0 : name;
        let part = this.#part;
        if (more && part === 0) part = native.decoder(this, label);
        this.#part = more ? part : 0;
        let text = part === 0 ? native.decode(bytes, label, this.#fatal) : native.decodePart(part, bytes, this.#fatal, !more);
        if (text === null) {
          this.#started = false;
          this.#part = 0;
          throw new TypeError('The encoded data was not valid.');
        }
        if (!this.#started && !this.#ignoreBom && text.charCodeAt(0) === 0xfeff && name.startsWith('utf-')) text = text.slice(1), this.#started = true;
        this.#started = more && (this.#started || text !== '');
        return text;
      }
    }
    tag(TextDecoder);
    return { TextEncoder, TextDecoder };
  });
  expose('atob', (text) => rare(8).atob(`${text}`));
  expose('btoa', (text) => rare(8).btoa(`${text}`));

  section('Crypto crypto', () => {
    class Crypto {
      constructor(key) { guard(key); }
      get subtle() { return secureContext ? cryptography().subtle : undefined; }
      getRandomValues(array) {
        if (!ArrayBuffer.isView(array)) throw new TypeError("parameter 1 is not of type 'ArrayBufferView'");
        if (array.byteLength > 65536) throw new DOMException('too many bytes requested', 'QuotaExceededError');
        bytesOf(array).set(rare(8).random(array.byteLength));
        return array;
      }
      randomUUID() {
        return newUuid();
      }
    }
    tag(Crypto);
    const crypto = new Crypto(only);
    return { Crypto, crypto };
  });

  // ----- blobs and forms -----

  {
    // The internals of the document that a blob comes from: this one, or another
    // of its origin. A class knows its own by what it has inside.
    const madeBy = (blob) => {
      if (typeof blob !== 'object' || blob === null) return undefined;
      if (internals.ownBlob?.(blob)) return internals;
      const other = native.kinOf?.(0, blob)?.internals;
      return other?.ownBlob?.(blob) ? other : undefined;
    };
    assign(internals, {
      isBlob: (v) => madeBy(v) !== undefined,
      isFile: (v) => madeBy(v)?.ownFile(v) === true,
      // Not to be changed. Throws if a file cannot be read.
      blobBytes: (v) => madeBy(v).ownBytes(v),
      blobSize: (v) => madeBy(v).ownSize(v),
    });
  }
  section('Blob File', () => {
    const typeOf = (type) => (/[^ -~]/.test(type = `${type}`) ? '' : type.toLowerCase());
    const optionsOf = (options, isFile) => {
      if (options === undefined || options === null) return { endings: 'transparent', type: '', time: undefined };
      if (typeof options !== 'object' && typeof options !== 'function') throw new TypeError('the options have to be an object');
      let { endings = 'transparent' } = options;
      endings = `${endings}`;
      if (endings !== 'transparent' && endings !== 'native') throw new TypeError(`'${endings}' is not a kind of line endings`);
      const { type = '' } = options;
      const out = { endings, type: typeOf(type), time: undefined };
      if (isFile) out.time = options.lastModified;
      if (out.time !== undefined) out.time = Math.trunc(+out.time) || 0;
      return out;
    };
    // Bytes of other windows of this origin are bytes, too.
    const isBuffer = (c) => c instanceof ArrayBuffer || (native.kind(c) === 6 && native.kinOf?.(0, c) !== undefined);
    const partsOf = (chunks) => {
      if (typeof chunks !== 'object' && typeof chunks !== 'function' || chunks === null) {
        throw new TypeError('the parts have to be a sequence');
      }
      const out = [];
      for (const c of each(pageSequence(chunks))) listPush(out, internals.isBlob(c) || ArrayBuffer.isView(c) || isBuffer(c) ? c : `${c}`);
      return out;
    };
    let fillBlob;
    class Blob {
      // Either the bytes, or `[id, start, size]` of a file that the user has
      // chosen, which is read each time.
      #bytes; #file; #type;
      constructor(chunks = undefined, options = undefined) {
        // Bytes that nobody else has.
        if (chunks === only) {
          this.#bytes = options.bytes;
          this.#file = options.file;
          this.#type = options.type;
          return;
        }
        // A file has read its arguments already.
        const { 0: list, 1: { endings, type } } = chunks === ready ? options : [chunks === undefined ? [] : partsOf(chunks), optionsOf(options, false)];
        if (list.length === 1 && typeof list[0] === 'object' && #bytes in list[0]) {
          this.#bytes = list[0].#bytes;
          this.#file = list[0].#file;
        } else {
          this.#bytes = joinBytes(listMap(list, (c) => (typeof c === 'string' ? native.encode(endings === 'native' ? c.replace(/\r\n?/g, '\n') : c)
            : internals.isBlob(c) ? internals.blobBytes(c) : bytesOf(c))));
        }
        this.#type = type;
      }
      static {
        // For a `File`, whose parent the page may have replaced.
        fillBlob = (b, { bytes, file, type }) => {
          b.#bytes = bytes;
          b.#file = file;
          b.#type = type;
        };
        internals.ownBytes = (b) => b.#all();
        internals.ownSize = (b) => (b.#file ? b.#file[2] : b.#bytes.length);
        internals.ownBlob = (b) => #bytes in b;
      }
      #part(from, size) {
        const id = this.#file[0];
        const start = this.#file[1];
        const bytes = new Uint8Array(size);
        if (!rare(6).readFile(id, start + from, bytes)) throw new DOMException('the file cannot be read', 'NotReadableError');
        return bytes;
      }
      #all() { return this.#file ? this.#part(0, this.#file[2]) : this.#bytes; }
      #own() { return this.#file ? this.#all() : this.#bytes.slice(); }
      get size() { return this.#file ? this.#file[2] : this.#bytes.length; }
      get type() { return this.#type; }
      slice(start = 0, end = this.size, type = '') {
        const { size } = this;
        const at = (v) => { v = Math.trunc(+v) || 0; return v < 0 ? Math.max(size + v, 0) : Math.min(v, size); };
        const from = at(start);
        const to = Math.max(at(end), from);
        type = typeOf(type);
        if (!this.#file) return new Blob(only, { bytes: this.#bytes.slice(from, to), type });
        const id = this.#file[0];
        const first = this.#file[1];
        return new Blob(only, { file: [id, first + from, to - from], type });
      }
      async text() { return native.decode(this.#all(), 0, false).replace(/^\ufeff/, ''); }
      async arrayBuffer() { return this.#own().buffer; }
      async bytes() { return this.#own(); }
      stream() {
        the('ReadableStream');
        return internals.byteStream(this.size, (at, size) => (this.#file ? this.#part(at, size) : this.#bytes.slice(at, at + size)));
      }
      textStream() { return this.stream().pipeThrough(new (the('TextDecoderStream'))()); }
    }
    const ready = {};
    tag(Blob);
    class File extends Blob {
      #name; #modified; #id; #path = '';
      constructor(chunks, name, options = undefined) {
        need(arguments, 2);
        let read;
        if (chunks !== only) {
          chunks = partsOf(chunks);
          name = `${name}`.toWellFormed();
          read = optionsOf(options, true);
        }
        super(ready, read ? [chunks, read] : [[], optionsOf(undefined, true)]);
        if (!read) {
          fillBlob(this, options);
          this.#id = options.file?.[0];
          this.#path = options.path ?? '';
        }
        this.#name = `${name}`;
        this.#modified = (read ? read.time : options.lastModified) ?? Math.floor(Date.now());
      }
      get name() { return this.#name; }
      get lastModified() { return this.#modified; }
      get lastModifiedDate() { return new InputDate(this.#modified); }
      get webkitRelativePath() { return this.#path; }
      static {
        // The host's number of a file that the user has chosen.
        internals.fileId = (f) => (#id in f ? f.#id : undefined);
        internals.ownFile = (f) => #id in f;
      }
    }
    tag(File);
    return { Blob, File };
  });
  // Text in an encoding that somebody has named, unless its first bytes say
  // which one it is.
  internals.decodeAs = (bytes, label) => {
    const { 0: a, 1: b, 2: c } = bytes;
    const mark = a === 0xef && b === 0xbb && c === 0xbf ? 'utf-8' : a === 0xff && b === 0xfe ? 'utf-16le' : a === 0xfe && b === 0xff ? 'utf-16be' : null;
    const name = mark ?? native.encodingOf(`${label}`) ?? 'utf-8';
    return new (the('TextDecoder'))(name).decode(bytes);
  };
  section('FileReader', () => {
    const binary = (bytes) => {
      let text = '';
      for (let i = 0; i < bytes.length; i += 4096) text += apply(String.fromCharCode, undefined, bytes.subarray(i, i + 4096));
      return text;
    };
    const asBuffer = (bytes) => bytes.slice().buffer;
    const asDataUrl = (bytes, blob) => `data:${blob.type || 'application/octet-stream'};base64,${rare(8).btoa(binary(bytes))}`;
    const asDecoded = (bytes, blob, label) => {
      const known = label === undefined ? null : native.encodingOf(`${label}`);
      return internals.decodeAs(bytes, known ?? /;\s*charset="?([^;"]+)/i.exec(blob.type)?.[1] ?? 'utf-8');
    };
    const blobOf = (args) => {
      need(args, 1);
      if (!internals.isBlob(args[0])) throw new TypeError("parameter 1 is not of type 'Blob'");
      return args[0];
    };
    class FileReader extends EventTarget {
      #state = 0; #result = null; #error = null;
      // Counts what has been begun, so that what was given up ends.
      #turn = 0;
      get readyState() { return this.#state; }
      get result() { return this.#result; }
      get error() { return this.#error; }
      #fire(type, loaded = 0, total = 0) {
        dispatch(this, new (the('ProgressEvent'))(type, { lengthComputable: total > 0, loaded, total }), true);
      }
      #read(args, convert, label = undefined) {
        const blob = blobOf(args);
        if (label !== undefined) label = `${label}`;
        if (this.#state === 1) throw new DOMException('the reader is busy', 'InvalidStateError');
        this.#state = 1;
        this.#result = this.#error = null;
        const turn = ++this.#turn;
        const { size } = blob;
        native.task(() => {
          if (turn !== this.#turn) return;
          this.#fire('loadstart', 0, size);
          native.task(() => {
            if (turn !== this.#turn) return;
            let bytes;
            try {
              bytes = internals.blobBytes(blob);
            } catch (e) {
              this.#error = e;
            }
            if (bytes !== undefined && size > 0) this.#fire('progress', size, size);
            if (turn !== this.#turn) return;
            this.#state = 2;
            if (bytes !== undefined) this.#result = convert(bytes, blob, label);
            this.#fire(bytes === undefined ? 'error' : 'load', size, size);
            if (turn === this.#turn) this.#fire('loadend', size, size);
          });
        });
      }
      readAsArrayBuffer(blob) { this.#read(arguments, asBuffer); }
      readAsBinaryString(blob) { this.#read(arguments, binary); }
      readAsText(blob, encoding = undefined) { this.#read(arguments, asDecoded, encoding); }
      readAsDataURL(blob) { this.#read(arguments, asDataUrl); }
      abort() {
        this.#result = null;
        if (this.#state !== 1) return;
        this.#state = 2;
        const turn = ++this.#turn;
        this.#error = new DOMException('the reading was given up', 'AbortError');
        this.#fire('abort');
        if (turn === this.#turn) this.#fire('loadend');
      }
    }
    constants(FileReader, 'EMPTY LOADING DONE');
    tag(FileReader);
    defineHandlers([FileReader.prototype], ['loadstart', 'progress', 'load', 'abort', 'error', 'loadend']);
    class FileReaderSync {
      readAsArrayBuffer(blob) { return asBuffer(internals.blobBytes(blobOf(arguments))); }
      readAsBinaryString(blob) { return binary(internals.blobBytes(blobOf(arguments))); }
      readAsText(blob, encoding = undefined) { return asDecoded(internals.blobBytes(blobOf(arguments)), blob, encoding); }
      readAsDataURL(blob) { return asDataUrl(internals.blobBytes(blobOf(arguments)), blob); }
    }
    tag(FileReaderSync);
    return { FileReader, FileReaderSync };
  });
  section('FormData', () => {
    class FormData {
      #list = [];
      static {
        // An overridden append can add entries to the source during construction.
        internals.formPairs = (value) => #list in value ? copyOf(value.#list) : undefined;
      }
      constructor(form, submitter, key = null, encoding) {
        if (form === undefined) return;
        checkElement(form, XHTML, 'form');
        const inputType = (e) => apply(toLowerCase, ownAttr(e, 'type') ?? '', []);
        let image = false;
        if (submitter != null) {
          const tag = apply(localNameOf, checkElement(submitter, XHTML), []);
          const type = tag === 'button' ? buttonType(submitter) : tag === 'input' ? inputType(submitter) : '';
          image = type === 'image';
          if (!image && type !== 'submit') throw new TypeError('the submitter is not a submit button');
          if (formOwner(submitter) !== form) throw new DOMException('the submitter is not of this form', 'NotFoundError');
        }
        // Constructors in different frames must see the same flag for this form.
        const owner = elsewhere(apply(ownerOfNode, form, [])) ?? internals;
        const building = owner.constructingEntryLists ??= new WeakSet();
        if (building.has(form)) throw new DOMException('already constructing the entry list', 'InvalidStateError');
        building.add(form);
        try {
          // Collect through the subclass's append, then isolate the event's list.
          this.#collect(owner, form, submitter, image, inputType, key === only ? encoding : 'UTF-8');
          const formData = new FormData();
          formData.#list = copyOf(this.#list);
          dispatch(form, new (the('FormDataEvent'))('formdata', { __proto__: null, bubbles: true, formData }), true);
          // Listeners may keep the event's FormData. Only the values are shared.
          this.#list = copyOf(formData.#list);
        } finally {
          building.delete(form);
        }
      }
      #collect(owner, form, submitter, image, inputType, encoding) {
        // Unlike form.elements, the entry list includes the chosen image in tree order.
        for (const e of each(owner.controlsOf(form, image))) {
          const tag = apply(localNameOf, e, []);
          if (apply(isOne, e, [':disabled'])) continue;
          const name = ownAttr(e, 'name');
          if (e === submitter) {
            if (image) {
              const prefix = name ? name + '.' : '';
              this.append(prefix + 'x', '0');
              this.append(prefix + 'y', '0');
            } else if (name) this.append(name, ownAttr(e, 'value') ?? '');
            continue;
          }
          if (tag.includes('-')) {
            const value = owner.customFormValue(e);
            if (value === null || ownAttr(e, 'disabled') !== null) continue;
            const pairs = typeof value === 'object'
              ? internals.formPairs(value) ?? native.kinOf?.(0, value)?.internals.formPairs?.(value) : undefined;
            if (pairs) for (const { 0: k, 1: v } of each(pairs)) this.append(k, v);
            else if (name) this.append(name, value);
            continue;
          }
          if (!name || /^(button|fieldset|object|output)$/.test(tag)) continue;
          if (tag === 'select') {
            for (const o of each(e.selectedOptions)) {
              if (!apply(isOne, o, [':disabled'])) this.append(name, o.value);
            }
          } else if (tag === 'input') {
            const type = inputType(e);
            if (/^(submit|button|reset|image)$/.test(type)) continue;
            if (type === 'file') {
              const files = owner.filesOf(e);
              for (let i = 0; i < files.length; i++) this.append(name, files[i]);
              if (!files.length) this.append(name, new (the('File'))(each([]), '', { type: 'application/octet-stream' }));
              continue;
            }
            if (/^(checkbox|radio)$/.test(type) && !e.checked) continue;
            const charset = type === 'hidden' && apply(toLowerCase, name, []) === '_charset_';
            this.append(name, charset ? encoding : e.value);
          } else this.append(name, e.value);
        }
      }
      append(k, v, name) {
        need(arguments, 2);
        listPush(this.#list, [`${k}`, internals.isBlob(v) ? (internals.isFile(v) && name === undefined ? v : new (the('File'))(each([v]), name ?? 'blob', { type: v.type })) : `${v}`]);
      }
      set(k, v, name) {
        const at = listFindIndex(this.#list, (p) => p[0] === `${k}`);
        this.delete(k);
        this.append(k, v, name);
        if (at >= 0) listSplice(this.#list, at, 0, listPop(this.#list));
      }
      delete(k) { this.#list = listFilter(this.#list, (p) => p[0] !== `${k}`); }
      get(k) { return listFind(this.#list, (p) => p[0] === `${k}`)?.[1] ?? null; }
      getAll(k) { return listMap(listFilter(this.#list, (p) => p[0] === `${k}`), (p) => p[1]); }
      has(k) { return listSome(this.#list, (p) => p[0] === `${k}`); }
      forEach(f, self) { for (const { 0: k, 1: v } of each(this)) apply(f, self, [v, k, this]); }
      keys() { return listMap(this.#list, (p) => p[0]).values(); }
      values() { return listMap(this.#list, (p) => p[1]).values(); }
      entries() { return listMap(this.#list, (p) => [...each(p)]).values(); }
      [Symbol.iterator]() { return this.entries(); }
    }
    tag(FormData);
    return { FormData };
  });

  // ----- fetch -----

  const pending = new Map();
  // What else is made with those interfaces.
  const net = () => values.fetchParts ?? (the('Request'), values.fetchParts);
  const { fetch } = {
    fetch(input, init = undefined) {
      try {
        need(arguments, 1);
        return net().fetch(input, init);
      } catch (error) {
        return Promise.reject(error);
      }
    },
  };
  section('Headers Request Response', () => {
    const TOKEN = /^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/;
    const FORBIDDEN_HEADER = new RegExp('^(?:accept-charset|accept-encoding|access-control-request-(?:headers|method'
      + '|private-network)|connection|content-length|cookie2?|date|dnt|expect|host|keep-alive|origin|referer'
      + '|set-cookie|te|trailer|transfer-encoding|upgrade|via|proxy-.*|sec-.*)$');
    const FORBIDDEN_METHOD = /^(?:connect|trace|track)$/i;
    const normalMethod = (m) => (/^(?:get|head|post|put|delete|options)$/i.test(m) ? m.toUpperCase() : m);
    // What a request without CORS may say to another origin.
    const isSimple = (k, v) => v.length <= 128
      && (/^(?:accept|accept-language|content-language)$/.test(k) || (k === 'content-type'
        && /^(?:application\/x-www-form-urlencoded|multipart\/form-data|text\/plain)\s*(?:;|$)/i.test(v)));
    class Headers {
      #list = new Map(); #cookies = [];
      // Who may change it: 'none' anybody, 'immutable' nobody; 'request',
      // 'request-no-cors' and 'response' ignore some names.
      #guard = 'none';
      constructor(init) {
        if (init !== undefined) this.#fill(init);
      }
      static {
        internals.headers = (init, guard, from) => {
          const h = new Headers();
          h.#guard = guard;
          if (init !== undefined && init !== null) h.#fill(init);
          else if (from) for (const { 0: k, 1: v } of each(from.#list)) h.append(k, v);
          return h;
        };
        internals.headerOf = (h, name) => h.#list.get(name);
        internals.freeze = (h) => { h.#guard = 'immutable'; return h; };
      }
      #fill(init) {
        if ((typeof init !== 'object' && typeof init !== 'function') || init === null) {
          throw new TypeError("parameter 1 is not of type 'HeadersInit'");
        }
        const iterate = init[Symbol.iterator];
        if (iterate === undefined || iterate === null) {
          listEach(Object.entries(init), (pair) => this.append(pair[0], pair[1]));
          return;
        }
        for (const pair of each(pageSequence(init, iterate))) {
          const [k, v, ...rest] = each(pageSequence(pair));
          if (v === undefined || rest.length) throw new TypeError('a header must be a name and a value');
          this.append(k, v);
        }
      }
      #name(k) {
        k = `${k}`;
        if (!TOKEN.test(k)) throw new TypeError(`'${k}' is not a valid header name`);
        return k.toLowerCase();
      }
      // The name and value to store, or undefined if the guard ignores them.
      #check(k, v) {
        k = this.#name(k);
        v = `${v}`.replace(/^[\t\n\r ]+|[\t\n\r ]+$/g, '');
        if (/[\0\r\n\u0100-\uffff]/.test(v)) throw new TypeError(`the value of '${k}' is not a valid header value`);
        return this.#admits(k, v) ? [k, v] : undefined;
      }
      #admits(k, v) {
        switch (this.#guard) {
          case 'immutable': throw new TypeError('the headers are immutable');
          case 'request': return !FORBIDDEN_HEADER.test(k);
          case 'request-no-cors': return isSimple(k, v);
          case 'response': return k !== 'set-cookie' && k !== 'set-cookie2';
          default: return true;
        }
      }
      append(k, v) {
        const entry = this.#check(k, v);
        if (entry === undefined) return;
        k = entry[0];
        v = entry[1];
        if (k === 'set-cookie') listPush(this.#cookies, v);
        const old = this.#list.get(k);
        const all = old === undefined ? v : `${old}, ${v}`;
        if (this.#guard === 'request-no-cors' && !isSimple(k, all)) return;
        this.#list.set(k, all);
      }
      set(k, v) {
        const entry = this.#check(k, v);
        if (entry === undefined) return;
        if (entry[0] === 'set-cookie') this.#cookies = [entry[1]];
        this.#list.set(entry[0], entry[1]);
      }
      get(k) { return this.#list.get(this.#name(k)) ?? null; }
      getSetCookie() { return [...each(this.#cookies)]; }
      has(k) { return this.#list.has(this.#name(k)); }
      delete(k) {
        k = this.#name(k);
        if (!this.#admits(k, '')) return;
        if (k === 'set-cookie') this.#cookies = [];
        this.#list.delete(k);
      }
      forEach(f, self) { for (const { 0: k, 1: v } of each(this)) apply(f, self, [v, k, this]); }
      keys() { return listMap([...each(this)], (p) => p[0]).values(); }
      values() { return listMap([...each(this)], (p) => p[1]).values(); }
      entries() { return listSort([...each(this.#list)], (a, b) => (a[0] < b[0] ? -1 : 1)).values(); }
      [Symbol.iterator]() { return this.entries(); }
    }
    tag(Headers);

    // A request or response body: bytes, a stream, or null, with its type.
    const makeBody = (body) => {
      if (body === undefined || body === null) return { bytes: null, type: null };
      if (isA('ReadableStream', body)) {
        if (internals.isLocked(body) || internals.isDisturbed(body)) throw new TypeError('body stream already read');
        return { stream: body, bytes: undefined, type: null };
      }
      if (internals.isBlob(body)) return { bytes: internals.blobBytes(body), type: body.type || null };
      if (body instanceof ArrayBuffer || ArrayBuffer.isView(body)) return { bytes: bytesOf(body).slice(), type: null };
      if (isA('URLSearchParams', body)) {
        return { bytes: native.encode(body.toString()), type: 'application/x-www-form-urlencoded;charset=UTF-8' };
      }
      if (isA('FormData', body)) {
        const boundary = `----formdata-${the('crypto').randomUUID()}`;
        const quote = (s) => s.replace(/\r\n|\r|\n/g, '%0D%0A').replace(/"/g, '%22');
        const chunks = [];
        for (const { 0: k, 1: v } of each(body)) {
          const file = internals.isFile(v);
          listAdd(chunks, native.encode(`--${boundary}\r\nContent-Disposition: form-data; name="${quote(k)}"${
            file ? `; filename="${quote(v.name)}"\r\nContent-Type: ${v.type || 'application/octet-stream'}` : ''}\r\n\r\n`),
          file ? internals.blobBytes(v) : native.encode(v), native.encode('\r\n'));
        }
        listPush(chunks, native.encode(`--${boundary}--\r\n`));
        return { bytes: joinBytes(chunks), type: `multipart/form-data; boundary=${boundary}` };
      }
      return { bytes: native.encode(`${body}`), type: 'text/plain;charset=UTF-8' };
    };
    class Body {
      #body; #used = false;
      constructor(key, body) { guardHeir(key); this.#body = body; }
      static {
        internals.bodyOf = (b) => b.#body;
        // Transfer through an identity transform, with backpressure and cancellation.
        internals.inheritBody = (b, from, clone) => {
          const body = from.#body;
          if (clone || !body.stream) {
            b.#body = internals.cloneBody(from);
          } else {
            if (from.bodyUsed || internals.isLocked(body.stream)) throw new TypeError('body stream already read');
            const pair = internals.transformPair((chunk, enqueue) => enqueue(chunk), () => {});
            b.#body = { ...body, stream: apply(originals.ReadableStream.pipeThrough, body.stream, [pair]) };
          }
          if (!clone) internals.use(from);
        };
        internals.cloneBody = (b) => {
          const body = b.#body;
          if (b.bodyUsed || body.stream?.locked) throw new TypeError('body stream already read');
          // Not the same object: the stream that one of them makes is not for the other.
          if (!body.stream) return { ...body };
          const { 0: one, 1: two } = body.stream.tee();
          body.stream = one;
          return { ...body, stream: two };
        };
        // Gives the body away, as `internals.drain` does.
        internals.drainBody = (b, take, end) => {
          const { stream, bytes } = b.#body;
          if (b.#used || stream !== undefined && (internals.isDisturbed(stream) || internals.isLocked(stream))) {
            return end(new TypeError('body stream already read'));
          }
          if (stream === undefined && bytes === null) return end();
          b.#used = true;
          if (stream !== undefined) return internals.drain(stream, take, end);
          const error = take(bytes);
          return error === undefined ? end() : end(error);
        };
        internals.use = (b) => { if (b.#body.stream || b.#body.bytes !== null) b.#used = true; };
      }
      get bodyUsed() {
        const { stream } = this.#body;
        return this.#used || (stream !== undefined && internals.isDisturbed(stream));
      }
      get body() { return this.#stream(); }
      #stream() {
        const b = this.#body;
        if (!b.stream && b.bytes === null) return null;
        return (b.stream ??= byteStream(b.bytes));
      }
      async #take() {
        if (this.bodyUsed || this.#body.stream?.locked) throw new TypeError('body stream already read');
        const b = this.#body;
        if (b.bytes === null) return new Uint8Array();
        this.#used = true;
        if (!b.stream) return b.bytes;
        const chunks = [];
        for await (const chunk of each(b.stream)) listPush(chunks, bytesOf(chunk));
        return joinBytes(chunks);
      }
      textStream() {
        const stream = this.#stream() ?? byteStream(new CallBytes());
        return apply(originals.ReadableStream.pipeThrough, stream, [new (the('TextDecoderStream'))()]);
      }
      async text() { return native.decode(await this.#take(), 0, false).replace(/^\uFEFF/, ''); }
      async json() { return JSON.parse(await this.text()); }
      async arrayBuffer() { return (await this.#take()).slice().buffer; }
      async bytes() { return (await this.#take()).slice(); }
      async blob() { return new (the('Blob'))(each([await this.#take()]), { type: this.headers.get('content-type') ?? '' }); }
      async formData() {
        const text = native.decode(await this.#take(), 0, false);
        const data = new (the('FormData'))();
        for (const { 0: k, 1: v } of each(new (the('URLSearchParams'))(text))) data.append(k, v);
        return data;
      }
    }
    // Body is a mixin. Keep its private storage and share the methods, but
    // expose each accessor only on receivers of its own interface.
    const withBody = (cls, accepts) => {
      const proto = setPrototypeOf(cls.prototype, objectPrototype);
      for (const key of each(ownKeys(Body.prototype))) {
        if (key !== 'constructor') defineProperty(proto, key, setPrototypeOf(getOwnPropertyDescriptor(Body.prototype, key), null));
      }
      for (const key of each(ownKeys(proto))) {
        const { get } = setPrototypeOf(getOwnPropertyDescriptor(proto, key), null);
        if (!get) continue;
        const checked = getOwnPropertyDescriptor({
          get [key]() {
            if (this === null || typeof this !== 'object' || !accepts(this)) badReceiver();
            return apply(get, this, []);
          },
        }, key);
        defineProperty(proto, key, { __proto__: null, get: checked.get });
      }
      tag(cls);
    };
    const MODES = ['cors', 'no-cors', 'same-origin'];
    const CREDENTIALS = ['same-origin', 'omit', 'include'];
    const REDIRECTS = ['follow', 'error', 'manual'];
    const CACHES = ['default', 'no-store', 'reload', 'no-cache', 'force-cache', 'only-if-cached'];
    const REFERRER_POLICIES = ['', 'no-referrer', 'no-referrer-when-downgrade', 'same-origin', 'origin',
      'strict-origin', 'origin-when-cross-origin', 'strict-origin-when-cross-origin', 'unsafe-url'];
    const oneOf = (name, values, value, fallback) => {
      if (value === undefined) return fallback;
      value = `${value}`;
      if (!values.includes(value)) throw new TypeError(`'${value}' is not a valid value for '${name}'`);
      return value;
    };
    class Request extends Body {
      #url; #method; #headers; #options;
      #fetchEvent = 0;
      constructor(input, init = undefined) {
        if (arguments.length === 0) throw new TypeError('1 argument required, but only 0 present');
        const cloning = init === only;
        const overrides = !cloning && init != null;
        init = cloning ? create(null) : init ?? {};
        const from = typeof input === 'object' && input !== null && #url in input ? input : null;
        const supplied = init.body;
        const hasBody = supplied !== undefined && supplied !== null;
        const inherited = !hasBody && from ? internals.bodyOf(from) : null;
        const body = inherited ?? makeBody(supplied);
        super(heir, body);
        const url = from ? from.#url : native.resolve(`${input}`);
        if (url === null) throw new TypeError(`Failed to parse URL from ${input}`);
        const { 2: user, 3: password } = native.url(url);
        if (user || password) throw new TypeError(`the URL contains a user name or password: ${url}`);
        this.#url = url;
        const old = from?.#options ?? {};
        // An explicit RequestInit can turn a navigation into an ordinary
        // fetch even if its mode maps to the same native CORS checks.
        if (from && !(overrides && old.mode === 'navigate')) this.#fetchEvent = from.#fetchEvent;
        const mode = oneOf('mode', MODES, init.mode, old.mode ?? 'cors');
        const options = this.#options = {
          destination: from ? from.#options.destination : '',
          mode,
          credentials: oneOf('credentials', CREDENTIALS, init.credentials, old.credentials ?? 'same-origin'),
          redirect: oneOf('redirect', REDIRECTS, init.redirect, old.redirect ?? 'follow'),
          cache: oneOf('cache', CACHES, init.cache, old.cache ?? 'default'),
          integrity: init.integrity === undefined ? old.integrity ?? '' : `${init.integrity}`,
          keepalive: init.keepalive === undefined ? !!old.keepalive : !!init.keepalive,
          referrer: old.referrer ?? 'about:client',
          referrerPolicy: oneOf('referrerPolicy', REFERRER_POLICIES, init.referrerPolicy, old.referrerPolicy ?? ''),
          signal: init.signal === undefined ? old.signal : init.signal,
        };
        const duplex = oneOf('duplex', ['half'], init.duplex, undefined);
        // Reading .body also makes a stream for a byte source.
        if (body.bytes === undefined && ((!inherited && !duplex) || options.keepalive || mode === 'no-cors')) {
          throw new TypeError('a streaming request requires duplex half, CORS or same-origin mode, and no keepalive');
        }
        if (options.cache === 'only-if-cached' && mode !== 'same-origin') {
          throw new TypeError("'only-if-cached' needs the mode 'same-origin'");
        }
        if (init.referrer !== undefined) {
          const referrer = `${init.referrer}`;
          const parsed = referrer === '' ? '' : native.resolve(referrer);
          if (parsed === null) throw new TypeError(`Failed to parse the referrer ${referrer}`);
          // The page cannot name others; "about:client" is the page itself.
          options.referrer = parsed === '' || native.url(parsed)[10] === ownOrigin ? parsed : 'about:client';
        }
        const method = `${init.method ?? from?.#method ?? 'GET'}`;
        if (!TOKEN.test(method)) throw new TypeError(`'${method}' is not a valid HTTP method`);
        if (FORBIDDEN_METHOD.test(method)) throw new TypeError(`the method '${method}' is not allowed`);
        this.#method = normalMethod(method);
        if (mode === 'no-cors' && !['GET', 'HEAD', 'POST'].includes(this.#method)) {
          throw new TypeError(`the method '${method}' needs CORS`);
        }
        if ((this.#method === 'GET' || this.#method === 'HEAD') && body.bytes !== null) {
          throw new TypeError('Request with GET/HEAD method cannot have body.');
        }
        this.#headers = internals.headers(init.headers, mode === 'no-cors' ? 'request-no-cors' : 'request', from?.#headers);
        if (body.type && !this.#headers.has('content-type')) this.#headers.set('content-type', body.type);
        if (inherited) internals.inheritBody(this, from, cloning);
      }
      static {
        internals.requestOptions = (r) => r.#options;
        internals.fetchEvent = (r) => r.#fetchEvent;
        // For the event `fetch`: the request that a document has made, with what
        // script cannot ask for itself.
        internals.asked = (id, url, method, headers, bytes, options) => {
          const r = new Request(url, { method, body: method === 'GET' || method === 'HEAD' ? undefined : bytes ?? undefined });
          r.#fetchEvent = id;
          assign(r.#options, options);
          r.#headers = internals.freeze(new Headers(walkPairs(headers)));
          return r;
        };
        internals.isRequest = (r) => typeof r === 'object' && r !== null && #url in r;
      }
      get url() { return this.#url; }
      get method() { return this.#method; }
      get headers() { return this.#headers; }
      get signal() { return this.#options.signal ?? (this.#options.signal = new (the('AbortController'))().signal); }
      get mode() { return this.#options.mode; }
      get credentials() { return this.#options.credentials; }
      get cache() { return this.#options.cache; }
      get redirect() { return this.#options.redirect; }
      get referrer() { return this.#options.referrer; }
      get referrerPolicy() { return this.#options.referrerPolicy; }
      get integrity() { return this.#options.integrity; }
      get keepalive() { return this.#options.keepalive; }
      get destination() { return this.#options.destination ?? ''; }
      get duplex() { return 'half'; }
      get isHistoryNavigation() { return false; }
      get isReloadNavigation() { return false; }
      clone() { return new Request(this, only); }
    }
    withBody(Request, internals.isRequest);
    // For these, there is no body, whatever arrives.
    const noBody = [101, 103, 204, 205, 304];
    class Response extends Body {
      // An opaque one has a name for what the host keeps of it; others from the
      // network have the number of their request.
      #status; #statusText; #url; #type; #redirected; #headers; #veil; #source;
      // `made` is for the engine: a finished body, headers and the rest.
      constructor(body = undefined, init, key, made) {
        if (key === only) {
          super(heir, body);
          this.#status = made.status;
          this.#statusText = made.statusText ?? '';
          this.#url = made.url;
          this.#type = made.type;
          this.#redirected = made.redirected;
          this.#headers = made.headers;
          this.#veil = made.veil;
          this.#source = made.source;
          return;
        }
        init = init ?? {};
        const content = makeBody(body);
        super(heir, content);
        const status = init.status === undefined ? 200 : Math.trunc(Number(init.status)) & 65535;
        if (status < 200 || status > 599) throw new RangeError('the status is out of range');
        if (body !== undefined && body !== null && noBody.includes(status)) {
          throw new TypeError(`a response with status ${status} cannot have a body`);
        }
        this.#status = status;
        this.#statusText = `${init.statusText ?? ''}`;
        if (/[\0\r\n\u0100-\uffff]/.test(this.#statusText)) throw new TypeError('the status text is not valid');
        this.#url = '';
        this.#type = 'default';
        this.#redirected = false;
        this.#headers = internals.headers(init.headers, 'response');
        if (content.type && !this.#headers.has('content-type')) this.#headers.set('content-type', content.type);
      }
      static {
        internals.received = (status, url, headers, bytes, type, redirected, text, veil, source) =>
          new Response(noBody.includes(status) ? { bytes: null, type: null } : isA('ReadableStream', bytes) ? { stream: bytes, type: null } : { bytes, type: null }, null, only,
            { status, url, type, redirected, veil, source, headers: internals.freeze(headers), statusText: text ?? (/^(data|blob):/.test(url) && status === 200 ? 'OK' : '') });
        internals.isResponse = (r) => #status in r;
        internals.veilOf = (r) => r.#veil;
        // What `WebAssembly.compileStreaming` was given, see `compiles.rs`.
        internals.compileFrom = (r, id) => {
          const { compileNamed, compilePiece, compileEnd } = rare(8);
          const refuse = (why) => compileEnd(id, new TypeError(why));
          if (typeof r !== 'object' || r === null || !(#status in r)) return refuse('the source is not a Response');
          if (r.#type !== 'basic' && r.#type !== 'cors' && r.#type !== 'default') return refuse(`nothing can be read of a response of the type '${r.#type}'`);
          if (r.#status < 200 || r.#status > 299) return refuse(`the response has the status ${r.#status}`);
          const type = internals.headerOf(r.#headers, 'content-type');
          if (type === undefined || !/^[\t ]*application\/wasm[\t ]*$/i.test(type)) return refuse(`the type of the response is '${type ?? ''}', not 'application/wasm'`);
          compileNamed(id, r.#url);
          internals.drainBody(r, (piece) => {
            const why = compilePiece(id, piece);
            return why === undefined ? undefined : new TypeError(why);
          }, function () { apply(compileEnd, undefined, arguments.length === 0 ? [id] : [id, arguments[0]]); });
        };
        // What a service worker tells of an answer. Script can put properties of
        // its own in front of the public ones. Where it came from is not among
        // them: the host knows that by the number of the request, `source`.
        internals.partsOf = (r) => [`${r.#status}`, r.#statusText, r.#type, `${r.#veil ?? ''}`, `${r.#source ?? ''}`, r.#redirected ? '1' : '',
          ...each(listFlat([...each(r.#headers)]))];
      }
      get status() { return this.#status; }
      get statusText() { return this.#statusText; }
      get ok() { return this.#status >= 200 && this.#status < 300; }
      get url() { return this.#url; }
      get type() { return this.#type; }
      get redirected() { return this.#redirected; }
      get headers() { return this.#headers; }
      clone() {
        const headers = internals.headers(undefined, 'none', this.#headers);
        return new Response(internals.cloneBody(this), null, only, {
          status: this.#status, statusText: this.#statusText, url: this.#url, type: this.#type,
          redirected: this.#redirected, veil: this.#veil, source: this.#source, headers: this.#type === 'default' ? headers : internals.freeze(headers),
        });
      }
      static json(data, init) {
        const text = JSON.stringify(data);
        if (text === undefined) throw new TypeError('the data cannot be turned into JSON');
        const headers = new Headers(init?.headers);
        if (!headers.has('content-type')) headers.set('content-type', 'application/json');
        return new Response(text, { status: init?.status, statusText: init?.statusText, headers });
      }
      static error() { return internals.received(0, '', new Headers(), null, 'error', false); }
      static redirect(url, status = 302) {
        const to = native.resolve(`${url}`);
        if (to === null) throw new TypeError(`Failed to parse URL from ${url}`);
        if (![301, 302, 303, 307, 308].includes(status)) throw new RangeError('the status is not that of a redirect');
        return new Response({ bytes: null, type: null }, null, only, {
          status, url: '', type: 'default', redirected: false, headers: internals.freeze(new Headers({ location: to })),
        });
      }
    }
    withBody(Response, internals.isResponse);

    // `options` are those of a Request, or the part of them that matters.
    const send = (url, method, headers, bytes, options, callbacks, fetchEvent = 0) => {
      const blob = objectUrls.get(beforeHash(url));
      if (blob !== undefined) {
        const h = new Headers({ 'content-type': blob.type, 'content-length': blob.size });
        later(() => {
          let bytes;
          try { bytes = internals.blobBytes(blob); } catch (e) { return callbacks.failed(e.message); }
          callbacks.done(200, url, h, bytes, 'basic', false);
        });
        return null;
      }
      const { mode, credentials, redirect, cache, integrity, referrer, referrerPolicy, keepalive } = options;
      const id = native.fetch(url, method, listFlat([...each(headers)]), bytes, [
        Math.max(0, MODES.indexOf(mode)), Math.max(0, CREDENTIALS.indexOf(credentials)),
        Math.max(0, REDIRECTS.indexOf(redirect)), Math.max(0, CACHES.indexOf(cache)), integrity ?? '',
        referrer === 'about:client' ? undefined : referrer, referrerPolicy ?? '', keepalive ? 1 : 0, fetchEvent,
      ]);
      if (typeof id === 'string') queueMicrotask(() => callbacks.failed(id));
      else pending.set(id, callbacks);
      return id;
    };
    // Bodies that arrive bit by bit, by request: what to do when there is more.
    const arrivals = new Map();
    const onArrived = () => {
      const id = native.arrived();
      const more = arrivals.get(id);
      arrivals.delete(id);
      more?.();
    };
    // Calls `take` with each piece, at last with `null` or a string that says
    // what went wrong.
    const follow = (id, take) => {
      for (;;) {
        const piece = native.nextPiece(id);
        if (piece === undefined) return void arrivals.set(id, () => follow(id, take));
        take(piece);
        if (piece === null || typeof piece === 'string') return;
      }
    };
    const forgetFetch = (id) => {
      pending.delete(id);
      arrivals.delete(id);
      if (typeof id === 'number') native.abortFetch(id);
    };
    // The body of a response to a request that a signal may still abort.
    const arriving = (id, signal) => {
      let more;
      let stop;
      return new (the('ReadableStream'))({
        type: 'bytes',
        start(controller) {
          stop = () => {
            if (id === 0) return;
            forgetFetch(id);
            id = 0;
            controller.error(signal.reason);
            more?.();
          };
          signal?.addEventListener('abort', stop, { once: true });
        },
        async pull(controller) {
          while (id !== 0) {
            const piece = native.nextPiece(id);
            if (piece === undefined) {
              await new Promise((resolve) => arrivals.set(id, more = resolve));
              continue;
            }
            if (piece !== null && typeof piece !== 'string') {
              if (piece.length === 0) continue;
              return controller.enqueue(piece);
            }
            id = 0;
            signal?.removeEventListener('abort', stop);
            if (piece === null) {
              controller.close();
              controller.byobRequest?.respond(0);
            } else controller.error(new TypeError(`network error: ${piece}`));
          }
        },
        cancel() {
          const old = id;
          id = 0;
          if (old !== 0) forgetFetch(old);
          more?.();
        },
      });
    };
    const fetchDone = (id, error, status, url, headers, body, type, redirected) => {
      const callbacks = pending.get(id);
      if (callbacks === undefined) return;
      pending.delete(id);
      if (error !== null) return callbacks.failed(error);
      const h = new Headers();
      for (let i = 0; i < headers.length; i += 2) h.append(headers[i], headers[i + 1]);
      const done = (data) => callbacks.done(status, beforeHash(url), h, data, type, redirected, id);
      // Whoever does not know what to do with a part gets the whole.
      if (body !== true || callbacks.parts) return done(body ?? new Uint8Array());
      const chunks = [];
      follow(id, (piece) => {
        if (piece === null) done(joinBytes(chunks));
        else if (typeof piece === 'string') callbacks.failed(piece);
        else listPush(chunks, piece);
      });
    };
    const fetch = async (input, init) => {
      const request = new Request(input, init);
      const { signal } = internals.requestOptions(request);
      if (signal?.aborted) throw signal.reason;
      const body = internals.bodyOf(request);
      const bytes = body.stream ? await request.bytes() : body.bytes;
      return new Promise((resolve, reject) => {
        const abort = () => {
          forgetFetch(id);
          reject(signal.reason);
        };
        const id = send(request.url, request.method, request.headers, bytes, internals.requestOptions(request), {
          parts: true,
          done(status, url, headers, data, type, redirected) {
            signal?.removeEventListener('abort', abort);
            if (data === true && noBody.includes(status)) forgetFetch(id), data = null;
            if (data === true) data = arriving(id, signal);
            // Nothing of an opaque response is here to begin with.
            if (type === 'opaque') resolve(internals.received(0, '', headers, null, type, false, undefined, id));
            else if (type === 'opaqueredirect') {
              resolve(internals.received(0, beforeHash(request.url), headers, null, type, false, undefined, undefined, id));
            } else resolve(internals.received(status, url, headers, data, type, redirected, undefined, undefined, id));
          },
          failed: (why) => reject(new TypeError(`Failed to fetch: ${why}`)),
        }, internals.fetchEvent(request));
        signal?.addEventListener('abort', abort, { once: true });
      });
    };

    const beacon = (url, data) => {
      const href = native.resolve(`${url}`);
      if (href === null || !/^https?:/.test(href)) throw new TypeError(`the URL ${url} is not valid`);
      const body = makeBody(data);
      if (body.stream) throw new TypeError('a stream cannot be sent');
      // What a page may leave behind when it goes away.
      if ((body.bytes?.length ?? 0) > 65_536) return false;
      const headers = new Headers(body.type ? { 'content-type': body.type } : undefined);
      // Like a form, a beacon may go anywhere; other types have to be allowed.
      const simple = !body.type || /^(?:text\/plain|multipart\/form-data|application\/x-www-form-urlencoded)/i.test(body.type);
      const options = { mode: simple ? 'no-cors' : 'cors', credentials: 'include', keepalive: true };
      return typeof send(href, 'POST', headers, body.bytes, options, { done() {}, failed() {} }) !== 'string';
    };
    return { 
      Headers, Request, Response,
      fetchParts: {
        TOKEN, FORBIDDEN_METHOD, normalMethod, makeBody, send, onArrived, follow, forgetFetch, fetchDone, fetch, beacon,
      },
    };
  });

  // ----- XMLHttpRequest -----

  section('XMLHttpRequestEventTarget XMLHttpRequestUpload XMLHttpRequest', () => {
    const { TOKEN, FORBIDDEN_METHOD, normalMethod, makeBody, send, forgetFetch } = net();
    class XMLHttpRequestEventTarget extends EventTarget {}
    defineHandlers([XMLHttpRequestEventTarget.prototype],
      ['loadstart', 'progress', 'abort', 'error', 'load', 'timeout', 'loadend']);
    class XMLHttpRequestUpload extends XMLHttpRequestEventTarget {}
    class XMLHttpRequest extends XMLHttpRequestEventTarget {
      #state = 0; #method; #url; #async = true; #headers; #run = 0; #timer = 0; #type = ''; #id;
      #status = 0; #finalUrl = ''; #received = null; #bytes = null; #cached; #document; #mime = null;
      #upload = new XMLHttpRequestUpload();
      #credentials = false; #sent = false;
      #timeout = 0;
      get timeout() { return this.#timeout; }
      set timeout(value) {
        const ms = value >>> 0;
        if (!this.#async && !inWorker) throw new DOMException('a synchronous document request has no timeout setting', 'InvalidAccessError');
        this.#timeout = ms;
      }
      get withCredentials() { return this.#credentials; }
      set withCredentials(v) {
        if (this.#state > 1 || this.#sent) throw new DOMException('the request was sent already', 'InvalidStateError');
        this.#credentials = !!v;
      }
      get upload() { return this.#upload; }
      get readyState() { return this.#state; }
      get status() { return this.#status; }
      get statusText() { return this.#status === 200 ? 'OK' : ''; }
      get responseURL() { return this.#finalUrl; }
      get responseType() { return this.#type; }
      set responseType(v) {
        // A `document` is no sink of trusted types: its markup comes from a
        // URL, even if that is a blob of script's own text.
        v = `${v}`;
        if (v === 'document' && inWorker) return;
        if (listIndexOf(['', 'arraybuffer', 'blob', 'json', 'text', 'document'], v) < 0) return;
        if (this.#state >= 3) throw new DOMException('the response has begun', 'InvalidStateError');
        if (!this.#async && !inWorker) throw new DOMException('a synchronous document request must use the default response', 'InvalidAccessError');
        this.#type = v;
      }
      #event(type, loaded = 0) {
        const event = type === 'readystatechange' ? new Event(type)
          : new (the('ProgressEvent'))(type, { lengthComputable: loaded > 0, loaded, total: loaded });
        dispatch(this, event, true);
      }
      #to(state) {
        this.#state = state;
        this.#event('readystatechange');
      }
      open(method, url, async = true) {
        need(arguments, 2);
        method = `${method}`;
        if (!TOKEN.test(method)) throw new DOMException(`'${method}' is not a valid HTTP method`, 'SyntaxError');
        if (FORBIDDEN_METHOD.test(method)) throw new DOMException(`the method '${method}' is not allowed`, 'SecurityError');
        const resolved = native.resolve(`${url}`);
        if (resolved === null) throw new DOMException('the URL is invalid', 'SyntaxError');
        if (!async && !inWorker && (this.#timeout || this.#type)) throw new DOMException('invalid synchronous request settings', 'InvalidAccessError');
        if (this.#sent) forgetFetch(this.#id);
        clearTimeout(this.#timer);
        this.#finalUrl = '';
        this.#run++;
        this.#sent = false;
        this.#method = normalMethod(method);
        this.#url = resolved;
        this.#async = !!async;
        this.#headers = internals.headers(undefined, 'request');
        this.#received = this.#bytes = null;
        this.#cached = this.#document = undefined;
        this.#status = 0;
        this.#to(1);
      }
      setRequestHeader(k, v) {
        need(arguments, 2);
        if (this.#state !== 1 || this.#sent) throw new DOMException('the request is not open', 'InvalidStateError');
        try {
          this.#headers.append(k, v);
        } catch (e) {
          throw new DOMException(e.message, 'SyntaxError');
        }
      }
      overrideMimeType(mime) {
        need(arguments, 1);
        if (this.#state > 2) throw new DOMException('the response is there already', 'InvalidStateError');
        this.#mime = `${mime}`;
      }
      send(data = null) {
        if (this.#state !== 1 || this.#sent) throw new DOMException('the request is not open', 'InvalidStateError');
        const run = ++this.#run;
        const body = makeBody(this.#method === 'GET' || this.#method === 'HEAD' ? null : data);
        if (body.type && !this.#headers.has('content-type')) this.#headers.set('content-type', body.type);
        if (run !== this.#run) return;
        this.#sent = true;
        if (!this.#async) return this.#sync(body.bytes);
        this.#event('loadstart');
        if (run !== this.#run) return;
        if (this.timeout > 0) this.#timer = setTimeout(() => run === this.#run && this.#fail('timeout'), this.timeout);
        this.#id = send(this.#url, this.#method, this.#headers, body.bytes, {
          mode: 'cors', credentials: this.#credentials ? 'include' : 'same-origin', referrer: 'about:client',
        }, {
          done: (status, url, headers, bytes) => {
            if (run !== this.#run) return;
            clearTimeout(this.#timer);
            this.#status = status;
            this.#finalUrl = url;
            this.#received = headers;
            this.#to(2);
            if (run !== this.#run) return;
            this.#bytes = bytes;
            this.#cached = this.#document = undefined;
            this.#to(3);
            if (run !== this.#run) return;
            this.#event('progress', bytes.length);
            if (run !== this.#run) return;
            this.#sent = false;
            this.#to(4);
            if (run !== this.#run) return;
            this.#event('load', bytes.length);
            if (run !== this.#run) return;
            this.#event('loadend', bytes.length);
          },
          failed: () => run === this.#run && this.#fail('error'),
        });
      }
      #sync(bytes) {
        const run = this.#run;
        const blob = objectUrls.get(beforeHash(this.#url));
        // The sixth argument requests a bounded wait. Always CORS, with
        // credentials only for the same origin unless explicitly requested.
        const result = blob === undefined
          ? native.fetch(this.#url, this.#method, listFlat([...each(this.#headers)]), bytes,
            [0, this.#credentials ? 2 : 0, 0, 0, '', undefined, '', 0], this.#timeout)
          : [200, this.#url, ['content-type', blob.type, 'content-length', blob.size], internals.blobBytes(blob)];
        this.#sent = false;
        if (typeof result === 'string') {
          this.#state = 4;
          throw new DOMException('synchronous request failed', result === 'TimeoutError' ? result : 'NetworkError');
        }
        const { 0: status, 1: url, 2: flat, 3: data } = result;
        this.#status = status;
        this.#finalUrl = beforeHash(url);
        this.#received = internals.headers(undefined, 'response');
        for (let i = 0; i < flat.length; i += 2) this.#received.append(flat[i], flat[i + 1]);
        this.#bytes = data;
        this.#cached = this.#document = undefined;
        this.#to(4);
        if (run !== this.#run) return;
        this.#event('load', data.length);
        if (run !== this.#run) return;
        this.#event('loadend', data.length);
      }
      #fail(type) {
        const run = ++this.#run;
        forgetFetch(this.#id);
        this.#sent = false;
        clearTimeout(this.#timer);
        this.#status = 0;
        this.#finalUrl = '';
        this.#bytes = this.#received = null;
        this.#cached = this.#document = undefined;
        this.#to(4);
        if (run !== this.#run) return;
        this.#event(type);
        if (run !== this.#run) return;
        this.#event('loadend');
      }
      abort() {
        const running = this.#state === 2 || this.#state === 3 || (this.#state === 1 && this.#sent);
        if (running) {
          const run = this.#run + 1;
          this.#fail('abort');
          if (run !== this.#run) return;
        }
        if (this.#state !== 4) return;
        this.#run++;
        this.#state = this.#status = 0;
        this.#finalUrl = '';
        this.#bytes = this.#received = null;
        this.#cached = this.#document = undefined;
      }
      getResponseHeader(k) {
        need(arguments, 1);
        return this.#received?.get(k) ?? null; }
      getAllResponseHeaders() {
        return this.#received ? listMap([...each(this.#received)], ({ 0: k, 1: v }) => `${k}: ${v}\r\n`).join('') : '';
      }
      #cache(run, value) {
        // Conversion can call script that reopens the request.
        if (this.#run === run && this.#bytes && value !== undefined) {
          this.#cached = value;
          this.#bytes = null;
        }
        return value;
      }
      get responseText() {
        if (this.#type !== '' && this.#type !== 'text') throw new DOMException('the response is not text', 'InvalidStateError');
        return this.#bytes ? this.#cache(this.#run, this.#text()) : (this.#cached ?? '');
      }
      get responseXML() {
        if (this.#type !== '' && this.#type !== 'document') throw new DOMException('the response is not a document', 'InvalidStateError');
        if (this.#type === 'document') return this.response;
        if (this.#state !== 4 || (!this.#bytes && this.#cached === undefined)) return null;
        if (this.#document !== undefined) return this.#document;
        const run = this.#run;
        const doc = this.#parse(false);
        if (run === this.#run) this.#document = doc;
        return doc;
      }
      #text() {
        const charset = (mime) => native.encodingOf(/;\s*charset="?([^;"\s]+)/i.exec(mime ?? '')?.[1] ?? '');
        return internals.decodeAs(this.#bytes, charset(this.#mime) ?? (/;\s*charset=/i.test(this.#mime ?? '') ? 'utf-8' : null) ?? charset(this.#received.get('content-type')) ?? 'utf-8');
      }
      // HTML only if a document was asked for.
      #parse(html) {
        const mime = `${this.#mime ?? this.#received.get('content-type') ?? 'text/xml'}`.split(';')[0].trim().toLowerCase();
        const text = () => this.#cached ?? this.#text();
        if (mime === 'text/html') return html ? inertDocument(text()) : null;
        if (!/^(text|application)\/xml$|\+xml$/.test(mime)) return null;
        const known = ['text/xml', 'application/xml', 'application/xhtml+xml', 'image/svg+xml'];
        const doc = inertDocument(text(), known.includes(mime) ? mime : 'application/xml');
        return doc.querySelector('parsererror') ? null : doc;
      }
      get response() {
        if (this.#type === '' || this.#type === 'text') return this.responseText;
        if (this.#state !== 4) return null;
        const run = this.#run;
        const bytes = this.#bytes;
        if (!bytes) return this.#cached ?? null;
        const mime = this.#mime ?? this.#received.get('content-type') ?? '';
        if (this.#type === 'arraybuffer') return this.#cache(run, bytes.slice().buffer);
        if (this.#type === 'blob') return this.#cache(run, new (the('Blob'))(each([bytes]), { type: mime }));
        if (this.#type === 'document') return this.#cache(run, this.#parse(true));
        try {
          return this.#cache(run, JSON.parse(native.decode(bytes, 0, false).replace(/^\ufeff/, '')));
        } catch {
          return this.#cache(run, null);
        }
      }
    }
    defineHandlers([XMLHttpRequest.prototype], ['readystatechange']);
    listEach(['UNSENT', 'OPENED', 'HEADERS_RECEIVED', 'LOADING', 'DONE'], (name, value) => {
      for (const target of each([XMLHttpRequest, XMLHttpRequest.prototype])) defineProperty(target, name, { value, enumerable: true });
    });
    tag(XMLHttpRequestEventTarget);
    tag(XMLHttpRequestUpload);
    tag(XMLHttpRequest);
    return { XMLHttpRequestEventTarget, XMLHttpRequestUpload, XMLHttpRequest };
  });

  // ----- connections -----

  const states = (cls, names) => listEach(names.split(' '), (name, value) => {
    for (const target of each([cls, cls.prototype])) defineProperty(target, name, { value, enumerable: true });
  });
  // Those that are not closed; they live as long as the connection.
  const sockets = new Map();
  let socketParts;
  const onSocket = () => {
    const [id, ...event] = each(socketParts?.socketEvent() ?? []);
    const socket = sockets.get(id);
    if (socket) internals.socketEvent(socket, ...each(event));
  };
  lazy('WebSocket', () => {
    socketParts = native.part(2);
    const wrong = (message) => { throw new DOMException(message, 'SyntaxError'); };
    class WebSocket extends EventTarget {
      #id = 0; #state = 0; #url; #asked; #protocol = ''; #extensions = ''; #binaryType = 'blob'; #unsent = 0;
      constructor(url, protocols = []) {
        super();
        const href = (native.resolve(`${url}`) ?? wrong(`Failed to parse URL from ${url}`)).replace(/^http/, 'ws');
        if (!/^wss?:/.test(href)) wrong('the URL of a WebSocket starts with ws: or wss:');
        if (href.includes('#')) wrong('the URL of a WebSocket has no fragment');
        const many = (typeof protocols === 'object' || typeof protocols === 'function') && protocols?.[Symbol.iterator];
        const asked = many ? Array.from(protocols, (p) => `${p}`) : [`${protocols}`];
        if (!listEvery(asked, (p) => /^[!#$%&'*+\-.^`|~\w]+$/.test(p)) || new Set(each(listMap(asked, (p) => p.toLowerCase()))).size !== asked.length) {
          wrong('the protocols are not valid or not unique');
        }
        this.#url = href;
        this.#asked = asked;
        const id = socketParts.openSocket(href, asked);
        if (typeof id === 'string') later(() => this.#fail(0, id));
        else sockets.set(this.#id = id, this);
      }
      static {
        internals.socketEvent = (socket, kind, ...args) => {
          if (kind === 0) socket.#opened(...each(args));
          else if (kind === 1) socket.#message(args[0]);
          else if (kind === 2) socket.#closed(...each(args));
          else socket.#fail(...each(args));
        };
      }
      #opened(protocol, extensions) {
        if (this.#state !== 0) return;
        if (protocol !== '' && !this.#asked.includes(protocol)) {
          // Nobody asked for it. The end follows as an event.
          socketParts.closeSocket(this.#id, false);
          return;
        }
        this.#state = 1;
        this.#protocol = protocol;
        this.#extensions = extensions;
        dispatch(this, new Event('open'), true);
      }
      #message(data) {
        // What is on its way when script closes the socket still arrives.
        if (this.#state !== 1 && this.#state !== 2) return;
        if (typeof data !== 'string') data = this.#binaryType === 'blob' ? new (the('Blob'))(only, { bytes: data, type: '' }) : data.buffer;
        const origin = /^[^/]*\/\/[^/?]*/.exec(this.#url)[0];
        dispatch(this, new (the('MessageEvent'))('message', { data, origin }), true);
      }
      #closed(unsent, code, reason) { this.#end(unsent, { code, reason, wasClean: true }); }
      #fail(unsent, why) {
        native.log(3, `the WebSocket connection to '${this.#url}' failed: ${why}`);
        this.#end(unsent, { code: 1006, reason: '', wasClean: false });
      }
      #end(unsent, how) {
        sockets.delete(this.#id);
        this.#id = 0;
        this.#state = 3;
        this.#unsent += unsent;
        if (!how.wasClean) dispatch(this, new Event('error'), true);
        dispatch(this, new (the('CloseEvent'))('close', how), true);
      }
      get url() { return this.#url; }
      get readyState() { return this.#state; }
      get protocol() { return this.#protocol; }
      get extensions() { return this.#extensions; }
      get bufferedAmount() { return this.#unsent + socketParts.unsent(this.#id); }
      get binaryType() { return this.#binaryType; }
      set binaryType(type) { if (type === 'blob' || type === 'arraybuffer') this.#binaryType = type; }
      send(data) {
        if (arguments.length === 0) throw new TypeError('nothing to send');
        if (this.#state === 0) throw new DOMException('the connection is not established yet', 'InvalidStateError');
        if (internals.isBlob(data)) data = internals.blobBytes(data);
        else if (data instanceof ArrayBuffer) data = new Uint8Array(data);
        else if (!ArrayBuffer.isView(data)) data = `${data}`;
        const open = this.#state === 1;
        const size = socketParts.sendSocket(open ? this.#id : 0, data);
        if (!open) this.#unsent += size;
      }
      close(code, reason = '') {
        if (code !== undefined) {
          code = Math.min(Math.max(Math.round(+code) || 0, 0), 65535);
          if (code !== 1000 && !(code >= 3000 && code <= 4999)) {
            throw new DOMException(`the code ${code} is not for scripts`, 'InvalidAccessError');
          }
        }
        reason = `${reason}`;
        if (socketParts.sendSocket(0, reason) > 123) wrong('the reason is too long');
        if (this.#state > 1) return;
        const opened = this.#state === 1;
        this.#state = 2;
        socketParts.closeSocket(this.#id, opened, code ?? (reason === '' ? undefined : 1000), reason);
      }
    }
    states(WebSocket, 'CONNECTING OPEN CLOSING CLOSED');
    defineHandlers([WebSocket.prototype], ['open', 'message', 'error', 'close']);
    tag(WebSocket);
    return WebSocket;
  });
  lazy('EventSource', () => {
    const { send, follow, forgetFetch } = net();
    class EventSource extends EventTarget {
      #state = 0; #url; #credentials; #id; #timer = 0; #wait = 3000; #failures = 0; #last = '';
      // Of the event that is arriving.
      #text = ''; #data = []; #size = 0; #type = ''; #newId = ''; #half = false; #decoder;
      constructor(url, options) {
        super();
        this.#url = native.resolve(`${url}`);
        if (this.#url === null) throw new DOMException(`Failed to parse URL from ${url}`, 'SyntaxError');
        this.#credentials = !!options?.withCredentials;
        this.#connect();
      }
      #connect() {
        const headers = new (the('Headers'))({ accept: 'text/event-stream', 'cache-control': 'no-cache' });
        if (this.#last !== '') headers.set('last-event-id', String.fromCharCode(...each(new (the('TextEncoder'))().encode(this.#last.slice(0, 1000)))));
        this.#text = this.#type = '';
        this.#data = [];
        this.#size = 0;
        this.#newId = this.#last;
        this.#half = false;
        this.#decoder = new (the('TextDecoder'))();
        const options = { mode: 'cors', credentials: this.#credentials ? 'include' : 'same-origin', cache: 'no-store' };
        let refused = true;
        const id = this.#id = send(this.#url, 'GET', headers, null, options, {
          parts: true,
          done: (status, url, answer, body) => {
            if (this.#state === 2) return;
            const type = (answer.get('content-type') ?? '').split(';')[0].trim().toLowerCase();
            if (status !== 200 || type !== 'text/event-stream') {
              if (body === true) forgetFetch(id);
              return this.#fail();
            }
            this.#failures = 0;
            this.#state = 1;
            dispatch(this, new Event('open'), true);
            if (body === true) return follow(id, (piece) => this.#take(piece));
            this.#take(body);
            this.#take(null);
          },
          // The host may say no at once, and will the next time.
          failed: () => { if (this.#state !== 2) refused ? this.#fail() : this.#again(); },
        });
        if (typeof id !== 'string') refused = false;
      }
      #fail() {
        this.#state = 2;
        dispatch(this, new Event('error'), true);
      }
      #again() {
        this.#state = 0;
        const wait = Math.min(this.#wait * 2 ** this.#failures++, Math.max(this.#wait, 300_000));
        this.#timer = setTimeout(() => this.#connect(), wait);
        dispatch(this, new Event('error'), true);
      }
      #take(piece) {
        if (this.#state !== 1) return;
        if (piece === null || typeof piece === 'string') return this.#again();
        // Only what is new is searched: a line can be long, and come in many pieces.
        const text = this.#decoder.decode(piece, { stream: true });
        let from = 0;
        // The other half of the last line end.
        if (this.#half && text !== '') {
          this.#half = false;
          if (text[0] === '\n') from = 1;
        }
        const end = /\r\n|\n|\r/g;
        end.lastIndex = from;
        for (let m; (m = end.exec(text)) !== null; from = end.lastIndex) {
          if (m[0] === '\r' && end.lastIndex === text.length) this.#half = true;
          const line = this.#text + text.slice(from, m.index);
          this.#text = '';
          this.#line(line);
          if (this.#state !== 1) return;
        }
        this.#text += text.slice(from);
        if (this.#text.length + this.#size > 1 << 26) {
          forgetFetch(this.#id);
          this.#fail();
        }
      }
      #line(line) {
        if (line === '') return this.#emit();
        const colon = line.indexOf(':');
        const field = colon < 0 ? line : line.slice(0, colon);
        const value = colon < 0 ? '' : line.slice(line[colon + 1] === ' ' ? colon + 2 : colon + 1);
        if (field === 'data') {
          listPush(this.#data, value);
          this.#size += value.length + 32;
        }
        else if (field === 'event') this.#type = value;
        else if (field === 'id') { if (!value.includes('\0')) this.#newId = value; }
        else if (field === 'retry' && /^\d+$/.test(value)) this.#wait = Math.min(+value, 2 ** 31 - 1);
      }
      #emit() {
        this.#last = this.#newId;
        const type = this.#type || 'message';
        const data = this.#data;
        this.#size = 0;
        this.#type = '';
        this.#data = [];
        if (data.length === 0) return;
        const origin = /^[^/]*\/\/[^/?]*/.exec(this.#url)?.[0] ?? 'null';
        dispatch(this, new (the('MessageEvent'))(type, { data: data.join('\n'), origin, lastEventId: this.#last }), true);
      }
      get url() { return this.#url; }
      get readyState() { return this.#state; }
      get withCredentials() { return this.#credentials; }
      close() {
        if (this.#state === 2) return;
        this.#state = 2;
        clearTimeout(this.#timer);
        forgetFetch(this.#id);
      }
    }
    states(EventSource, 'CONNECTING OPEN CLOSED');
    defineHandlers([EventSource.prototype], ['open', 'message', 'error']);
    tag(EventSource);
    return EventSource;
  });
