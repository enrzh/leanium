  // ===== prelude_handles.js: files and folders of the user, to read and to write =====

  // Script knows each by a number that the browser has given it for one that the user has chosen,
  // or for one in such a folder. The browser does all there is to do, and says what came of it:
  // see handles.rs in lean_window for the words. In a database there is only a name that is made up
  // here; what it stands for, and whether the page gets to see that again, is up to the browser.
  //
  // The files that pages keep for themselves have a path instead of a number, '' being the folder
  // above all: see own_files.rs. They are asked for on the spot, and the user has no say in them.
  section('FileSystemHandle FileSystemFileHandle FileSystemDirectoryHandle FileSystemWritableFileStream '
    + 'showOpenFilePicker showSaveFilePicker showDirectoryPicker', () => {
    // Bytes that go to the browser at once, and most wishes that wait there.
    const PIECE = 720000;
    const MOST = 16;
    const facts = new WeakMap();
    const factsOf = (handle) => facts.get(handle) ?? guard(handle);
    const { split } = String.prototype;
    const { asyncIterator } = Symbol;
    const parted = (text, mark) => apply(split, text, [mark]);

    // What there is to do with own files, by number.
    const { 0: FIND, 1: LIST, 2: REMOVE, 3: MOVE, 4: STAT, 5: LOAD, 6: OPEN, 7: READ, 8: WRITE, 9: CUT, 10: SIZE, 11: FLUSH, 12: CLOSE, 13: DROP }
      = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13];
    // Bytes of them at a time.
    const PART = 4 << 20;
    const own = (deed, path, at = 0, count = 0, more = '') => native.part(0).idbFile(deed, 0, at, count, path, more);
    const held = (deed, id, at = 0, count = 0, more = '') => native.part(0).idbFile(deed, id, at, count, '', more);
    const ownHandle = (path, isFolder) => {
      const handle = new (isFolder ? FileSystemDirectoryHandle : FileSystemFileHandle)(only);
      facts.set(handle, { id: '', isFolder, name: apply(cut, path, [apply(lastIndexOf, path, ['/']) + 1]), path });
      return handle;
    };
    const isOwn = (handle) => factsOf(handle).path !== undefined;
    const below = (path, name) => (path === '' ? name : `${path}/${name}`);
    internals.ownFolder = () => {
      own(FIND, '', 1);
      return ownHandle('', true);
    };
    internals.isOwnHandle = (handle) => facts.get(handle)?.path !== undefined;
    // The bytes of something that holds some.
    const heldBytes = (data) => {
      if (!ArrayBuffer.isView(data) && !(data instanceof ArrayBuffer) && !(window.SharedArrayBuffer && data instanceof SharedArrayBuffer)) {
        throw new TypeError('there are no bytes in this');
      }
      return bytesOf(data);
    };
    const writeOwn = (id, bytes, at) => {
      const { buffer, byteOffset, length } = bytes;
      for (let i = 0; i < length; i += PART) held(WRITE, id, at + i, 0, new Uint8Array(buffer, byteOffset + i, Math.min(PART, length - i)));
    };

    const waiting = [];
    let busy = 0;
    const heard = (answer) => {
      if (answer === null) throw new DOMException('the page may not do this', 'NotAllowedError');
      const rest = apply(cut, answer, [1]);
      if (!begins(answer, '-')) return rest;
      const { 0: name, 1: why = 'the browser cannot do this' } = parted(rest, ':');
      throw new DOMException(why, name);
    };
    const ask = (text, bytes = undefined) => ownPromise(askNow(text, bytes));
    const askNow = async (text, bytes) => {
      while (busy >= MOST) await ownPromise(new Promise((go) => { listPush(waiting, go); }));
      busy++;
      try {
        return heard(await permissions().ask(8, text, bytes));
      } finally {
        busy--;
        if (waiting.length > 0) listShift(waiting)();
      }
    };
    // An answer with one in it: number, kind and name.
    const handleOf = (line) => {
      const first = apply(indexOf, line, [' ']);
      const isFolder = line[first + 1] === 'd';
      const handle = new (isFolder ? FileSystemDirectoryHandle : FileSystemFileHandle)(only);
      facts.set(handle, { id: apply(cut, line, [0, first]), isFolder, name: apply(cut, line, [first + 3]) });
      return handle;
    };
    // What a number is to be had for: one from a database has none before it is used.
    const idOf = (handle) => ownPromise(idNow(handle));
    const idNow = async (handle) => {
      const its = factsOf(handle);
      if (its.id === '') {
        const line = await ask(`take\n${its.token}`);
        its.id = apply(cut, line, [0, apply(indexOf, line, [' '])]);
      }
      return its.id;
    };
    const shelve = async ({ id, token }) => {
      try {
        await ask(`keep\n${id}\n${token}`);
      } catch {
        // It is not there the next time.
      }
    };
    // For databases: a name for it and what script sees of it; undefined if it is none.
    internals.handleParts = (handle) => {
      const its = facts.get(handle);
      if (its === undefined) return undefined;
      if (its.path !== undefined) return [`/${its.path}`, its.name, its.isFolder];
      if (its.token === undefined) {
        its.token = the('crypto').randomUUID();
        shelve(its);
      }
      return [its.token, its.name, its.isFolder];
    };
    internals.handleFrom = ({ 0: token, 1: name, 2: isFolder }) => {
      if (begins(token, '/')) return ownHandle(apply(cut, token, [1]), isFolder);
      const handle = new (isFolder ? FileSystemDirectoryHandle : FileSystemFileHandle)(only);
      facts.set(handle, { id: '', isFolder, name, token });
      return handle;
    };
    // Another one for the same.
    internals.handleAgain = (handle) => {
      const its = facts.get(handle);
      if (its === undefined) return undefined;
      const again = new (its.isFolder ? FileSystemDirectoryHandle : FileSystemFileHandle)(only);
      facts.set(again, its);
      return again;
    };
    const handlesOf = (text) => (text === '' ? [] : listMap(parted(text, '\n'), handleOf));
    const fileName = (name) => {
      name = `${name}`;
      if (name === '' || name === '.' || name === '..' || /[/\\\0-\x1f\x7f]/.test(name)) throw new TypeError(`'${name}' is not a name`);
      return name;
    };
    const modeOf = (options) => {
      const { mode = 'read' } = options ?? {};
      if (`${mode}` !== 'read' && `${mode}` !== 'readwrite') throw new TypeError(`'${mode}' is not a mode`);
      return `${mode}`;
    };
    const now = async (handle) => (isOwn(handle) ? 'granted' : await ask(`may\n${await idOf(handle)}`));
    // Whether it may be read: only one from a database may not.
    const seen = async (handle) => (factsOf(handle).token === undefined ? 'granted' : await ask(`sees\n${await idOf(handle)}`));
    const mayRead = async (handle) => {
      const before = await ownPromise(seen(handle));
      return before === 'prompt' ? await ask(`show\n${await idOf(handle)}`) : before;
    };
    // Asks the user if he has not said yes before.
    const mayWrite = async (handle) => {
      const before = await ownPromise(now(handle));
      return before === 'prompt' ? await ask(`allow\n${await idOf(handle)}`) : before;
    };
    const needWrite = async (handle) => {
      if (await ownPromise(mayWrite(handle)) !== 'granted') throw new DOMException('the user does not allow it', 'NotAllowedError');
    };

    const needOwn = (handle) => {
      const its = factsOf(handle);
      if (its.path === undefined) throw new DOMException('only files that the page keeps for itself can do this', 'NotSupportedError');
      return its;
    };

    class FileSystemHandle {
      constructor(key) { guardHeir(key); }
      get kind() { return factsOf(this).isFolder ? 'directory' : 'file'; }
      get name() { return factsOf(this).name; }
      async isSameEntry(other) {
        const { 0: a, 1: b } = [factsOf(this), factsOf(other)];
        if (isOwn(this) || isOwn(other)) return a.path === b.path && a.isFolder === b.isFolder;
        return a === b || await idOf(this) === await idOf(other);
      }
      async queryPermission(options = undefined) { return modeOf(options) === 'read' ? await ownPromise(seen(this)) : await ownPromise(now(this)); }
      async requestPermission(options = undefined) { return modeOf(options) === 'read' ? await ownPromise(mayRead(this)) : await ownPromise(mayWrite(this)); }
      async remove(options = undefined) {
        const { path } = needOwn(this);
        own(REMOVE, path, options?.recursive ? 1 : 0);
      }
      // To another folder, by another name, or both.
      async move(to, name = undefined) {
        need(arguments, 1);
        const its = needOwn(this);
        const isFolder = facts.get(to)?.isFolder === true;
        const folder = isFolder ? needOwn(to).path : apply(cut, its.path, [0, Math.max(0, apply(lastIndexOf, its.path, ['/']))]);
        name = isFolder ? (name === undefined ? its.name : fileName(name)) : fileName(to);
        const path = below(folder, name);
        own(MOVE, its.path, 0, 0, path);
        its.path = path;
        its.name = name;
      }
    }
    tag(FileSystemHandle);

    class FileSystemFileHandle extends FileSystemHandle {
      constructor(key) {
        guard(key);
        super(heir);
      }
      async getFile() {
        const { name, path } = factsOf(this);
        if (path !== undefined) {
          const stat = native.decode(own(STAT, path), 0, false);
          const { 0: length, 1: time, 2: version } = parted(stat, ' ');
          const size = +length, lastModified = +time;
          const bytes = new Uint8Array(size);
          for (let at = 0; at < size; at += PART) {
            const part = own(LOAD, path, at, PART, version);
            if (part.length !== Math.min(size - at, PART)) throw new DOMException('short read', 'NotReadableError');
            bytes.set(part, at);
            if (part.length < PART) break;
          }
          return new (the('File'))(only, name, { bytes, type: '', lastModified });
        }
        const id = await idOf(this);
        const { 0: numbers, 1: type } = parted(await ask(`file\n${id}`), '\n');
        const { 0: file, 1: size, 2: lastModified } = parted(numbers, ' ');
        return new (the('File'))(only, name, { file: [+file, 0, +size], type, lastModified: +lastModified });
      }
      async createWritable(options = undefined) {
        const keep = !!options?.keepExistingData;
        const { path } = factsOf(this);
        if (path !== undefined) return new FileSystemWritableFileStream(only, { isOwn: true, swap: own(OPEN, path, keep ? 2 : 1), at: 0 });
        await ownPromise(needWrite(this));
        const swap = await ask(`start\n${await idOf(this)}\n${keep ? 1 : 0}`);
        return new FileSystemWritableFileStream(only, { swap, at: 0 });
      }
    }
    if (internals.dedicated) {
      define(FileSystemFileHandle.prototype, {
        async createSyncAccessHandle(options = undefined) {
          const { path } = factsOf(this);
          const { mode = 'readwrite' } = options ?? {};
          if (`${mode}` !== 'readwrite') throw new TypeError(`'${mode}' is not a mode here`);
          if (path === undefined) throw new DOMException('only files that the page keeps for itself can do this', 'InvalidStateError');
          return new FileSystemSyncAccessHandle(only, own(OPEN, path));
        },
      });
    }
    tag(FileSystemFileHandle);

    // All of it is done when the call returns.
    class FileSystemSyncAccessHandle {
      #id; #at = 0;
      constructor(key, id) {
        guard(key);
        this.#id = id;
      }
      get mode() { return this.#id, 'readwrite'; }
      #open() {
        if (this.#id === 0) throw new DOMException('the file is closed', 'InvalidStateError');
        return this.#id;
      }
      read(buffer, options = undefined) {
        need(arguments, 1);
        const to = heldBytes(buffer);
        const at = options?.at === undefined ? this.#at : place(options.at, 'position');
        const id = this.#open();
        const { length } = to;
        let done = 0;
        while (done < length) {
          const wanted = Math.min(PART, length - done);
          const part = held(READ, id, at + done, wanted);
          to.set(part, done);
          done += part.length;
          if (part.length < wanted) break;
        }
        this.#at = at + done;
        return done;
      }
      write(buffer, options = undefined) {
        need(arguments, 1);
        const from = heldBytes(buffer);
        const at = options?.at === undefined ? this.#at : place(options.at, 'position');
        writeOwn(this.#open(), from, at);
        this.#at = at + from.length;
        return from.length;
      }
      truncate(size) {
        need(arguments, 1);
        size = place(size, 'size');
        held(CUT, this.#open(), size);
        this.#at = Math.min(this.#at, size);
      }
      getSize() { return held(SIZE, this.#open()); }
      flush() { held(FLUSH, this.#open()); }
      close() {
        const id = this.#id;
        if (id !== 0) held(CLOSE, id);
        this.#id = 0;
      }
    }
    tag(FileSystemSyncAccessHandle);

    // The names after each other, so that a large folder is not in memory at once.
    async function* walk(handle, give) {
      const { path } = factsOf(handle);
      if (path !== undefined) {
        for (let last = ''; ;) {
          const some = own(LIST, path, 0, 0, last);
          if (some.length === 0) return;
          for (let i = 0; i < some.length; i += 2) yield give(ownHandle(below(path, some[i]), some[i + 1]));
          last = some[some.length - 2];
        }
      }
      const id = await idOf(handle);
      let last = '';
      for (;;) {
        const some = handlesOf(await ask(`list\n${id}\n${last}`));
        if (some.length === 0) return;
        for (let i = 0; i < some.length; i++) yield give(some[i]);
        last = factsOf(some[some.length - 1]).name;
      }
    }
    const child = async (handle, kind, name, options) => {
      name = fileName(name);
      const create = !!options?.create;
      const { path } = factsOf(handle);
      if (path !== undefined) {
        own(FIND, below(path, name), kind === 'd' ? 1 : 0, create ? 1 : 0);
        return ownHandle(below(path, name), kind === 'd');
      }
      const id = await idOf(handle);
      const get = (make) => ask(`child\n${id}\n${kind}${make}\n${name}`);
      if (!create) return handleOf(await get(0));
      try {
        return handleOf(await get(0));
      } catch (e) {
        if (e.name !== 'NotFoundError') throw e;
      }
      await ownPromise(needWrite(handle));
      return handleOf(await get(1));
    };
    class FileSystemDirectoryHandle extends FileSystemHandle {
      constructor(key) {
        guard(key);
        super(heir);
      }
      entries() { return walk(this, (handle) => [factsOf(handle).name, handle]); }
      keys() { return walk(this, (handle) => factsOf(handle).name); }
      values() { return walk(this, (handle) => handle); }
      async getFileHandle(name, options = undefined) { return child(this, 'f', name, options); }
      async getDirectoryHandle(name, options = undefined) { return child(this, 'd', name, options); }
      async removeEntry(name, options = undefined) {
        name = fileName(name);
        const { path } = factsOf(this);
        if (path !== undefined) return void own(REMOVE, below(path, name), options?.recursive ? 1 : 0);
        const id = await idOf(this);
        await ownPromise(needWrite(this));
        await ask(`remove\n${id}\n${options?.recursive ? 1 : 0}\n${name}`);
      }
      async resolve(other) {
        const { 0: { path }, 1: { path: inner } } = [factsOf(this), factsOf(other)];
        if (path !== undefined || inner !== undefined) {
          if (path === inner) return [];
          const start = path === '' ? '' : `${path}/`;
          return path === undefined || inner === undefined || !begins(inner, start) ? null : parted(apply(cut, inner, [start.length]), '/');
        }
        const answer = await ask(`where\n${await idOf(this)}\n${await idOf(other)}`);
        return answer === '' ? null : answer === '.' ? [] : parted(apply(cut, answer, [2]), '/');
      }
    }
    defineProperty(FileSystemDirectoryHandle.prototype, asyncIterator, {
      value: FileSystemDirectoryHandle.prototype.entries, writable: true, configurable: true,
    });
    tag(FileSystemDirectoryHandle);

    // What is written goes to a file beside, which takes the place of the other in the end.
    const put = async (state, data, at) => {
      const bytes = internals.isBlob(data) ? internals.blobBytes(data)
        : ArrayBuffer.isView(data) || data instanceof ArrayBuffer ? new CallBytes(bytesOf(data)) : native.encode(`${data}`);
      if (state.isOwn) {
        writeOwn(state.swap, bytes, at);
        state.at = at + bytes.length;
        return;
      }
      const { buffer, byteOffset, length } = bytes;
      for (let i = 0; i < length; i += PIECE) {
        await ask(`put\n${state.swap}\n${at + i}\n`, new CallBytes(buffer, byteOffset + i, Math.min(PIECE, length - i)));
      }
      state.at = at + length;
    };
    const place = (value, what) => {
      value = +value;
      if (!(value >= 0 && value <= Number.MAX_SAFE_INTEGER)) throw new TypeError(`the ${what} is not a number of bytes`);
      return Math.trunc(value);
    };
    const written = async (state, chunk) => {
      const isOrder = typeof chunk === 'object' && chunk !== null && !internals.isBlob(chunk) && !ArrayBuffer.isView(chunk) && !(chunk instanceof ArrayBuffer);
      if (!isOrder) return put(state, chunk, state.at);
      const { type, position, size, data } = chunk;
      const missing = (what) => new DOMException(`there is no ${what}`, 'SyntaxError');
      switch (`${type}`) {
        case 'write':
          if (data === undefined || data === null) throw missing('data');
          return put(state, data, position === undefined || position === null ? state.at : place(position, 'position'));
        case 'seek':
          if (position === undefined || position === null) throw missing('position');
          state.at = place(position, 'position');
          return undefined;
        case 'truncate': {
          if (size === undefined || size === null) throw missing('size');
          const to = place(size, 'size');
          if (state.isOwn) held(CUT, state.swap, to);
          else await ask(`cut\n${state.swap}\n${to}`);
          state.at = Math.min(state.at, to);
          return undefined;
        }
        default: throw new TypeError(`'${type}' is nothing to do with a file`);
      }
    };
    const PageWritable = the('WritableStream');
    class FileSystemWritableFileStream extends PageWritable {
      constructor(key, state) {
        guard(key);
        let dropped = false;
        const discard = async () => {
          if (dropped) return;
          dropped = true;
          if (state.isOwn) held(DROP, state.swap);
          else await ask(`drop\n${state.swap}`);
        };
        super({
          __proto__: null,
          write: async (chunk) => {
            try { await ownPromise(written(state, chunk)); }
            catch (error) {
              try { await ownPromise(discard()); } catch {}
              throw error;
            }
          },
          close: async () => {
            if (!state.isOwn) return ask(`end\n${state.swap}`);
            try { held(CLOSE, state.swap); }
            catch (error) {
              try { await ownPromise(discard()); } catch {}
              throw error;
            }
          },
          abort: discard,
        });
      }
      write(data) { return internals.writeOnce(this, data); }
      seek(position) { return internals.writeOnce(this, { type: 'seek', position }); }
      truncate(size) { return internals.writeOnce(this, { type: 'truncate', size }); }
    }
    tag(FileSystemWritableFileStream);

    // The endings that the page names, as one word.
    const endingsOf = (options) => {
      const { types, excludeAcceptAllOption } = options ?? {};
      const out = [];
      for (const type of each(types === undefined ? [] : [...each(pageSequence(types))])) {
        const { accept = {} } = type;
        for (const key of each(ownKeys(accept))) {
          const list = accept[key];
          for (const end of each(typeof list === 'string' ? [list] : [...each(pageSequence(list))])) {
            if (!/^\.[\w+.-]{1,16}$/.test(`${end}`)) throw new TypeError(`'${end}' is not the end of a name`);
            listPush(out, `${end}`);
          }
        }
      }
      if (excludeAcceptAllOption && out.length === 0) throw new TypeError('no file would be left');
      return out;
    };
    // The click counts only as long as nothing waits before this.
    const pick = async (text) => handlesOf(heard(await permissions().ask(8, text)));
    const showOpenFilePicker = async (options = undefined) => {
      endingsOf(options);
      return await ownPromise(pick(`open\n${options?.multiple ? 1 : 0}`));
    };
    const showSaveFilePicker = async (options = undefined) => {
      const { 0: end = '' } = endingsOf(options);
      let { suggestedName: name } = options ?? {};
      name = name === undefined || name === null ? 'Untitled' : `${name}`;
      if (apply(indexOf, name, ['.']) < 0) name += end;
      return (await ownPromise(pick(`save\n${apply(cut, name, [0, 500])}`)))[0];
    };
    const showDirectoryPicker = async (options = undefined) => {
      const mode = modeOf(options);
      const { 0: folder } = await ownPromise(pick('folder'));
      if (mode === 'readwrite') await ownPromise(needWrite(folder));
      return folder;
    };
    return {
      FileSystemHandle, FileSystemFileHandle, FileSystemDirectoryHandle, FileSystemWritableFileStream, FileSystemSyncAccessHandle,
      showOpenFilePicker, showSaveFilePicker, showDirectoryPicker,
    };
  });
