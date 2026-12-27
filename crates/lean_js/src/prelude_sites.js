
  // ===== prelude_sites.js: smaller things that sites ask for: compressed streams, cookieStore, permissions =====

  section('CompressionStream DecompressionStream', () => {
    // Lengths and distances of RFC 1951: the first one of each code, and how many more bits it has.
    const LENGTHS = new Uint16Array(29);
    const LENGTH_BITS = new Uint8Array(29);
    const DISTANCES = new Uint16Array(30);
    const DISTANCE_BITS = new Uint8Array(30);
    for (let i = 0, at = 3; i < 28; i++) {
      LENGTHS[i] = at;
      at += 1 << (LENGTH_BITS[i] = i < 8 ? 0 : (i >> 2) - 1);
    }
    LENGTHS[28] = 258;
    for (let i = 0, at = 1; i < 30; i++) {
      DISTANCES[i] = at;
      at += 1 << (DISTANCE_BITS[i] = i < 4 ? 0 : (i >> 1) - 1);
    }
    const WINDOW = 32768;
    const crcTable = new Int32Array(256);
    for (let n = 0; n < 256; n++) {
      let c = n;
      for (let k = 0; k < 8; k++) c = c & 1 ? (c >>> 1) ^ 0xedb88320 : c >>> 1;
      crcTable[n] = c;
    }
    // The check sums at the end: that of gzip, that of zlib, and none.
    const sums = {
      __proto__: null,
      gzip: { first: -1, add(c, bytes, from, to) {
        for (let i = from; i < to; i++) c = crcTable[(c ^ bytes[i]) & 255] ^ (c >>> 8);
        return c;
      }, last: (c) => ~c },
      deflate: { first: 1, add(c, bytes, from, to) {
        let a = c & 0xffff;
        let b = c >>> 16;
        while (from < to) {
          const end = Math.min(to, from + 3800);
          for (; from < end; from++) b += a += bytes[from];
          a %= 65521;
          b %= 65521;
        }
        return (b << 16) | a;
      }, last: (c) => c | 0 },
      'deflate-raw': { first: 0, add: () => 0, last: () => 0 },
    };
    const reversed = (code, length) => {
      let out = 0;
      for (; length > 0; length--, code >>= 1) out = (out << 1) | (code & 1);
      return out;
    };
    const broken = () => new TypeError('the compressed data is not valid');
    // What the next bits stand for, by those bits: the symbol and, in the low four bits, how many they are.
    const tableOf = (lengths, from, to) => {
      const count = new Uint16Array(16);
      for (let i = from; i < to; i++) count[lengths[i]]++;
      count[0] = 0;
      const next = new Uint16Array(17);
      let most = 1;
      let left = 1;
      for (let n = 1; n < 16; n++) {
        next[n + 1] = (next[n] + count[n]) << 1;
        if (count[n] > 0) most = n;
        left = (left << 1) - count[n];
        if (left < 0) throw broken();
      }
      const table = new Uint16Array(1 << most);
      for (let i = from; i < to; i++) {
        const n = lengths[i];
        if (n === 0) continue;
        for (let at = reversed(next[n]++, n); at < table.length; at += 1 << n) table[at] = ((i - from) << 4) | n;
      }
      return table;
    };
    const fixedLengths = new Uint8Array(288);
    for (let i = 0; i < 288; i++) fixedLengths[i] = i < 144 ? 8 : i < 256 ? 9 : i < 280 ? 7 : 8;
    let fixedTables;
    const ORDER = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];

    // What is thrown where a step needs more than there is yet: it is taken again then.
    const SHORT = {};
    const inflater = (format, push) => {
      const sum = sums[format];
      let check = sum.first;
      let total = 0;
      // What has come and is not used, and the bits that are taken out of it already.
      let data = new Uint8Array(0);
      let next = 0;
      let bits = 0;
      let count = 0;
      let out = new Uint8Array(1 << 12);
      let at = 0;
      let told = 0;
      // 0 the head, 1 the head of a block, 2 bytes as they are, 3 codes, 4 the end, 5 nothing.
      let stage = 0;
      let last = 0;
      let left = 0;
      let tables;
      const tell = () => {
        if (at === told) return;
        check = sum.add(check, out, told, at);
        total = (total + at - told) | 0;
        push(out.slice(told, at));
        told = at;
      };
      // Space for some more: the last part stays, as what comes refers to it.
      const room = (n) => {
        while (at + n > out.length) {
          if (out.length < 1 << 17) {
            const larger = new Uint8Array(out.length * 4);
            larger.set(out);
            out = larger;
          } else {
            tell();
            out.copyWithin(0, at - WINDOW, at);
            at = told = WINDOW;
          }
        }
      };
      const fill = () => {
        while (count < 16 && next < data.length) {
          bits |= data[next++] << count;
          count += 8;
        }
      };
      const take = (n) => {
        if (count < n) {
          fill();
          if (count < n) throw SHORT;
        }
        const value = bits & ((1 << n) - 1);
        bits >>>= n;
        count -= n;
        return value;
      };
      const symbol = (table) => {
        fill();
        const found = table[bits & (table.length - 1)];
        const n = found & 15;
        if (n === 0 || n > count) throw count < 16 ? SHORT : broken();
        bits >>>= n;
        count -= n;
        return found >> 4;
      };
      const begin = () => {
        if (format === 'gzip') {
          if (take(16) !== 0x8b1f || take(8) !== 8) throw broken();
          const flags = take(8);
          if (flags & 0xe0) throw broken();
          for (let i = 0; i < 6; i++) take(8);
          if (flags & 4) for (let n = take(16); n > 0; n--) take(8);
          if (flags & 8) while (take(8) !== 0);
          if (flags & 16) while (take(8) !== 0);
          if (flags & 2) take(16);
        } else if (format === 'deflate') {
          const first = take(8);
          const second = take(8);
          if ((first & 15) !== 8 || first >> 4 > 7 || (first * 256 + second) % 31 !== 0 || second & 32) throw broken();
        }
        stage = 1;
      };
      const beginBlock = () => {
        const final = take(1);
        const kind = take(2);
        if (kind === 3) throw broken();
        if (kind === 0) {
          take(count & 7);
          const n = take(16);
          if ((n ^ take(16)) !== 0xffff) throw broken();
          left = n;
          stage = 2;
        } else if (kind === 1) {
          tables = fixedTables ??= { text: tableOf(fixedLengths, 0, 288), far: tableOf(new Uint8Array(30).fill(5), 0, 30) };
          stage = 3;
        } else {
          const texts = 257 + take(5);
          const fars = 1 + take(5);
          const codes = 4 + take(4);
          if (texts > 286 || fars > 30) throw broken();
          const own = new Uint8Array(19);
          for (let i = 0; i < codes; i++) own[ORDER[i]] = take(3);
          const table = tableOf(own, 0, 19);
          const lengths = new Uint8Array(texts + fars);
          for (let i = 0; i < lengths.length;) {
            const code = symbol(table);
            if (code < 16) {
              lengths[i++] = code;
              continue;
            }
            if (code === 16 && i === 0) throw broken();
            const value = code === 16 ? lengths[i - 1] : 0;
            const n = code === 16 ? 3 + take(2) : code === 17 ? 3 + take(3) : 11 + take(7);
            if (i + n > lengths.length) throw broken();
            lengths.fill(value, i, i += n);
          }
          if (lengths[256] === 0) throw broken();
          tables = { text: tableOf(lengths, 0, texts), far: tableOf(lengths, texts, texts + fars) };
          stage = 3;
        }
        last = final;
      };
      const copy = () => {
        if (left > 0 && count >= 8) {
          room(1);
          out[at++] = take(8);
          left--;
        } else if (left > 0) {
          const size = Math.min(left, data.length - next, 1 << 15);
          if (size === 0) throw SHORT;
          room(size);
          out.set(data.subarray(next, next + size), at);
          at += size;
          next += size;
          left -= size;
        }
        if (left === 0) stage = last ? 4 : 1;
      };
      const expand = () => {
        const { text, far } = tables;
        const code = symbol(text);
        if (code < 256) {
          if (at === out.length) room(1);
          out[at++] = code;
          return;
        }
        if (code === 256) {
          stage = last ? 4 : 1;
          return;
        }
        if (code > 285) throw broken();
        const length = LENGTHS[code - 257] + take(LENGTH_BITS[code - 257]);
        const from = symbol(far);
        if (from > 29) throw broken();
        const distance = DISTANCES[from] + take(DISTANCE_BITS[from]);
        if (distance > at) throw broken();
        room(length);
        for (const end = at + length; at < end; at++) out[at] = out[at - distance];
      };
      const finish = () => {
        tell();
        take(count & 7);
        if (format === 'gzip') {
          const low = take(16);
          if ((low | (take(16) << 16)) !== sum.last(check)) throw broken();
          const size = take(16);
          if ((size | (take(16) << 16)) !== total) throw broken();
        } else if (format === 'deflate') {
          let wanted = 0;
          for (let i = 0; i < 4; i++) wanted = (wanted << 8) | take(8);
          if (wanted !== sum.last(check)) throw broken();
        }
        stage = 5;
      };
      const steps = [begin, beginBlock, copy, expand, finish];
      return {
        add(bytes) {
          if (next < data.length) {
            const joined = new Uint8Array(data.length - next + bytes.length);
            joined.set(data.subarray(next));
            joined.set(bytes, data.length - next);
            data = joined;
          } else data = bytes;
          next = 0;
          let step = 0;
          let held = 0;
          let holds = 0;
          try {
            while (stage < 5) {
              step = next;
              held = bits;
              holds = count;
              steps[stage]();
            }
          } catch (e) {
            if (e !== SHORT) throw e;
            next = step;
            bits = held;
            count = holds;
            tell();
            return;
          }
          if (count > 0 || next < data.length) throw new TypeError('there is something behind the compressed data');
        },
        end() { if (stage < 5) throw new TypeError('the compressed data is not complete'); },
      };
    };

    const lengthCodes = new Uint8Array(259);
    for (let i = 0; i < 29; i++) lengthCodes.fill(i, LENGTHS[i]);
    lengthCodes[258] = 28;
    const distanceCode = (d) => {
      if (d < 5) return d - 1;
      const high = 31 - Math.clz32(d - 1);
      return high * 2 + (((d - 1) >> (high - 1)) & 1);
    };
    const BLOCK = 1 << 16;
    // Blocks of 64 KB with the codes that are fixed, or as they are where that is shorter.
    const deflater = (format, push) => {
      const sum = sums[format];
      let check = sum.first;
      let total = 0;
      let begun = false;
      // What was before, and behind it what is to be packed.
      const data = new Uint8Array(WINDOW + BLOCK);
      let start = 0;
      let end = 0;
      let bits = 0;
      let count = 0;
      const head = new Int32Array(1 << 15);
      const before = new Int32Array(WINDOW + BLOCK);
      const codes = new Uint16Array(288);
      {
        const next = { __proto__: null, 7: 0, 8: 48, 9: 400 };
        for (let i = 0; i < 288; i++) {
          if (i === 280) next[8] = 192;
          codes[i] = reversed(next[fixedLengths[i]]++, fixedLengths[i]);
        }
      }
      const pack = (last) => {
        const size = end - start;
        const out = new Uint8Array(size + (size >> 3) + 64);
        let at = 0;
        const put = (value, n) => {
          bits |= value << count;
          count += n;
          while (count >= 8) {
            out[at++] = bits;
            bits >>>= 8;
            count -= 8;
          }
        };
        if (!begun) {
          begun = true;
          if (format === 'gzip') for (const b of each([31, 139, 8, 0, 0, 0, 0, 0, 0, 255])) put(b, 8);
          if (format === 'deflate') put(0x9c78, 16);
        }
        const from = { at, bits, count };
        put(last ? 3 : 2, 3);
        head.fill(-1);
        const hash = (i) => ((data[i] << 10) ^ (data[i + 1] << 5) ^ data[i + 2]) & 0x7fff;
        const note = (i) => {
          if (i + 2 >= end) return;
          const h = hash(i);
          before[i] = head[h];
          head[h] = i;
        };
        for (let i = 0; i < start; i++) note(i);
        const limit = from.at + size + 8;
        let i = start;
        while (i < end && at < limit) {
          let best = 0;
          let where = 0;
          if (i + 2 < end) {
            const most = Math.min(258, end - i);
            let other = head[hash(i)];
            for (let tries = 0; tries < 24 && other >= 0 && i - other <= WINDOW; tries++, other = before[other]) {
              if (data[other + best] !== data[i + best]) continue;
              let n = 0;
              while (n < most && data[other + n] === data[i + n]) n++;
              if (n > best) {
                best = n;
                where = i - other;
                if (n === most) break;
              }
            }
          }
          if (best < 3) {
            put(codes[data[i]], fixedLengths[data[i]]);
            note(i++);
            continue;
          }
          const code = lengthCodes[best];
          put(codes[257 + code], fixedLengths[257 + code]);
          put(best - LENGTHS[code], LENGTH_BITS[code]);
          const far = distanceCode(where);
          put(reversed(far, 5), 5);
          put(where - DISTANCES[far], DISTANCE_BITS[far]);
          for (const to = i + best; i < to; i++) note(i);
        }
        put(codes[256], 7);
        if (i < end || at > from.at + size + 5) {
          ({ at, bits, count } = from);
          // One of these holds one byte less than a block.
          for (let i = start; ;) {
            const n = Math.min(end - i, 65535);
            put(last && i + n === end ? 1 : 0, 3);
            if (count > 0) put(0, 8 - count);
            put(n, 16);
            put(~n & 0xffff, 16);
            out.set(data.subarray(i, i + n), at);
            at += n;
            i += n;
            if (i === end) break;
          }
        }
        check = sum.add(check, data, start, end);
        total = (total + size) | 0;
        if (last) {
          if (count > 0) put(0, 8 - count);
          const c = sum.last(check);
          if (format === 'gzip') for (const n of each([c, total])) for (let i = 0; i < 32; i += 8) put((n >>> i) & 255, 8);
          if (format === 'deflate') for (let i = 24; i >= 0; i -= 8) put((c >>> i) & 255, 8);
        }
        if (at > 0) push(out.slice(0, at));
        const kept = Math.min(end, WINDOW);
        data.copyWithin(0, end - kept, end);
        start = end = kept;
      };
      return {
        add(bytes) {
          for (let at = 0; at < bytes.length;) {
            const n = Math.min(bytes.length - at, start + BLOCK - end);
            data.set(bytes.subarray(at, at + n), end);
            at += n;
            end += n;
            if (end === start + BLOCK) pack(false);
          }
        },
        end() { pack(true); },
      };
    };

    const bytesOf = (v) => {
      if (ArrayBuffer.isView(v)) return new Uint8Array(v.buffer, v.byteOffset, v.byteLength).slice();
      if (!/^\[object (?:Shared)?ArrayBuffer\]$/.test(apply(objectPrototype.toString, v, []))) throw new TypeError('the chunk is not a BufferSource');
      return new Uint8Array(v).slice();
    };
    const known = (format) => {
      format = `${format}`;
      if (!(format in sums)) throw new TypeError(`'${format}' is no format for compression`);
      return format;
    };
    const paired = (each, end) => (the('TransformStream'), internals.transformPair)(each, end);
    class CompressionStream {
      #pair;
      constructor(format) {
        need(arguments, 1);
        format = known(format);
        // The tables are for those that get something.
        let to;
        let out;
        const it = () => to ??= deflater(format, (bytes) => out(bytes));
        this.#pair = paired((chunk, push) => {
          out = push;
          it().add(bytesOf(chunk));
        }, (push) => {
          out = push;
          it().end();
          to = undefined;
        });
      }
      get readable() { return this.#pair.readable; }
      get writable() { return this.#pair.writable; }
    }
    class DecompressionStream {
      #pair;
      constructor(format) {
        need(arguments, 1);
        format = known(format);
        let out;
        let from;
        const it = () => from ??= inflater(format, (bytes) => out(bytes));
        this.#pair = paired((chunk, push) => {
          out = push;
          const bytes = bytesOf(chunk);
          if (bytes.length > 0) it().add(bytes);
        }, () => {
          it().end();
          from = undefined;
        });
      }
      get readable() { return this.#pair.readable; }
      get writable() { return this.#pair.writable; }
    }
    tag(CompressionStream);
    tag(DecompressionStream);
    return { CompressionStream, DecompressionStream };
  });

  section('Permissions PermissionStatus', () => {
    const facts = new WeakMap();
    class PermissionStatus extends EventTarget {
      constructor(key) {
        guard(key);
        super();
      }
      get name() { return facts.get(this).name; }
      get state() { return facts.get(this).state(); }
    }
    defineHandlers([PermissionStatus.prototype], ['change']);
    tag(PermissionStatus);
    // Those that the browser asks for each time do not say more.
    const notifications = () => {
      const now = permissions().notifications();
      return now === 'default' ? 'prompt' : now;
    };
    const always = (state) => () => state;
    const states = {
      __proto__: null, notifications, push: notifications, geolocation: always('prompt'), 'clipboard-read': always('prompt'),
      'clipboard-write': always('granted'), 'screen-wake-lock': always('granted'), camera: always('prompt'), microphone: always('prompt'),
      'persistent-storage': () => (native.part(0).idbUsage(0)[2] === 1 ? 'granted' : 'prompt'), 'storage-access': always(isForeign() ? 'prompt' : 'granted'),
      midi: always('denied'), 'background-sync': always('denied'), accelerometer: always('denied'), gyroscope: always('denied'),
      magnetometer: always('denied'), 'local-fonts': always('denied'), 'window-management': always('denied'),
    };
    class Permissions {
      constructor(key) { guard(key); }
      async query(descriptor) {
        need(arguments, 1);
        const name = `${descriptor.name}`;
        const state = states[name];
        if (state === undefined) throw new TypeError(`there is no permission '${name}'`);
        const status = new PermissionStatus(only);
        facts.set(status, { name, state });
        return status;
      }
    }
    tag(Permissions);
    return { Permissions, PermissionStatus, permissions: new Permissions(only) };
  });
  // Whether the document is in one of another site.
  const isForeign = () => {
    try {
      return window.top !== window && !window.top.document;
    } catch {
      return true;
    }
  };
  define(Document.prototype, {
    async hasStorageAccess() { return this === document && !isForeign(); },
    async requestStorageAccess() {
      if (isForeign()) throw new DOMException('the document gets no cookies of its site here', 'NotAllowedError');
    },
    get prerendering() { return false; },
    get wasDiscarded() { return false; },
  });

  section('CookieStore CookieChangeEvent', () => {
    class CookieChangeEvent extends Event {
      #changed; #deleted;
      constructor(type, init = {}) {
        super(type, init);
        this.#changed = freeze([...each(pageSequence(init.changed ?? []))]);
        this.#deleted = freeze([...each(pageSequence(init.deleted ?? []))]);
      }
      get changed() { return this.#changed; }
      get deleted() { return this.#deleted; }
    }
    tag(CookieChangeEvent);
    const { get: read, set: write } = getOwnPropertyDescriptor(Document.prototype, 'cookie');
    const all = () => {
      const out = [];
      for (const part of each(apply(read, document, []).split('; '))) {
        if (part === '') continue;
        const at = part.indexOf('=');
        listPush(out, { name: at < 0 ? '' : part.slice(0, at), value: part.slice(at + 1) });
      }
      return out;
    };
    // The name that is asked for; undefined for any.
    const wanted = (given) => {
      if (typeof given !== 'object' || given === null) return `${given}`;
      if (given.url !== undefined && beforeHash(native.resolve(`${given.url}`) ?? '') !== beforeHash(href)) throw new TypeError('only cookies for this page can be read');
      return given.name === undefined ? undefined : `${given.name}`;
    };
    const put = (store, init, gone) => {
      const { name, value = '', domain = null, path = '/', expires = null, sameSite = 'strict' } = init;
      const texts = [`${name}`, `${value}`, domain === null ? '' : `${domain}`, `${path}`, `${sameSite}`];
      for (const text of each(texts)) if (/[;\0-\x08\x0a-\x1f\x7f]/.test(text)) throw new TypeError('a cookie cannot have this character');
      if (texts[0].includes('=') || texts[0] === '' && texts[1].includes('=')) throw new TypeError('the name of a cookie has no =');
      if (!/^(?:strict|lax|none)$/.test(texts[4])) throw new TypeError(`'${texts[4]}' is no value of sameSite`);
      let line = `${texts[0]}=${texts[1]}; Path=${texts[3]}; SameSite=${texts[4]}`;
      if (texts[2] !== '') line += `; Domain=${texts[2]}`;
      if (parts.protocol === 'https:') line += '; Secure';
      if (init.partitioned) line += '; Partitioned';
      const until = gone ? 0 : expires === null ? NaN : +expires;
      if (until === until) line += `; Expires=${new Date(until).toUTCString()}`;
      const had = listFind(all(), (c) => c.name === texts[0]) !== undefined;
      apply(write, document, [line]);
      if (gone && !had) return;
      const cookie = gone ? { name: texts[0], value: undefined } : { name: texts[0], value: texts[1] };
      later(() => dispatch(store, new CookieChangeEvent('change', gone ? { deleted: [cookie] } : { changed: [cookie] }), true));
    };
    class CookieStore extends EventTarget {
      constructor(key) {
        guard(key);
        super();
      }
      async get(name) {
        need(arguments, 1);
        name = wanted(name);
        if (name === undefined) throw new TypeError('the name of the cookie is missing');
        return listFind(all(), (c) => c.name === name) ?? null;
      }
      async getAll(name = {}) {
        name = wanted(name);
        return listFilter(all(), (c) => name === undefined || c.name === name);
      }
      async set(name, value) {
        need(arguments, 1);
        put(this, typeof name === 'object' && name !== null ? name : { name, value }, false);
      }
      async delete(name) {
        need(arguments, 1);
        const init = typeof name === 'object' && name !== null ? name : { name };
        put(this, { name: init.name, domain: init.domain, path: init.path, partitioned: init.partitioned }, true);
      }
    }
    defineHandlers([CookieStore.prototype], ['change']);
    tag(CookieStore);
    return { CookieStore, CookieChangeEvent };
  });
  lazy('cookieStore', () => new (the('CookieStore'))(only), true);

  section('DOMQuad', () => {
    const point = (p) => new (the('DOMPoint'))(p?.x ?? 0, p?.y ?? 0, p?.z ?? 0, p?.w ?? 1);
    class DOMQuad {
      #points;
      constructor(p1 = undefined, p2 = undefined, p3 = undefined, p4 = undefined) { this.#points = [point(p1), point(p2), point(p3), point(p4)]; }
      static fromRect({ x = 0, y = 0, width = 0, height = 0 } = {}) {
        return new DOMQuad({ x, y }, { x: x + width, y }, { x: x + width, y: y + height }, { x, y: y + height });
      }
      static fromQuad({ p1, p2, p3, p4 } = {}) { return new DOMQuad(p1, p2, p3, p4); }
      get p1() { return this.#points[0]; }
      get p2() { return this.#points[1]; }
      get p3() { return this.#points[2]; }
      get p4() { return this.#points[3]; }
      getBounds() {
        const { 0: a, 1: b, 2: c, 3: d } = this.#points;
        const left = Math.min(a.x, b.x, c.x, d.x);
        const top = Math.min(a.y, b.y, c.y, d.y);
        return new (the('DOMRect'))(left, top, Math.max(a.x, b.x, c.x, d.x) - left, Math.max(a.y, b.y, c.y, d.y) - top);
      }
      toJSON() { return { p1: this.p1, p2: this.p2, p3: this.p3, p4: this.p4 }; }
    }
    tag(DOMQuad);
    return { DOMQuad };
  });

  // The bars of the window, which are always there.
  lazy('BarProp', (name) => {
    const cls = illegal(name);
    define(cls.prototype, { get visible() { return true; } });
    return cls;
  });
  lazy('locationbar menubar personalbar scrollbars statusbar toolbar', () => new (the('BarProp'))(only), true);
  lazy('clientInformation', () => the('navigator'), true);
  extend('HTMLScriptElement', (p) => defineProperty(p.constructor, 'supports', {
    value: { supports(type) { return /^(?:classic|module|importmap)$/.test(`${type}`); } }.supports, writable: true, enumerable: true, configurable: true,
  }));
