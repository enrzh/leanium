  // ===== prelude_handles.js: files and folders of the user, to read and to write =====

  // Script knows each by a number that the browser has given it for one that the user has chosen,
  // or for one in such a folder. The browser does all there is to do, and says what came of it:
  // see handles.rs in lean_window for the words. In a database there is only a name that is made up
  // here; what it stands for, and whether the page gets to see that again, is up to the browser.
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

    const waiting = [];
    let busy = 0;
    const heard = (answer) => {
      if (answer === null) throw new DOMException('the page may not do this', 'NotAllowedError');
      const rest = apply(cut, answer, [1]);
      if (!begins(answer, '-')) return rest;
      const { 0: name, 1: why = 'the browser cannot do this' } = parted(rest, ':');
      throw new DOMException(why, name);
    };
    const ask = async (text, bytes = undefined) => {
      while (busy >= MOST) await new Promise((go) => { listPush(waiting, go); });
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
    const idOf = async (handle) => {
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
      if (its.token === undefined) {
        its.token = the('crypto').randomUUID();
        shelve(its);
      }
      return [its.token, its.name, its.isFolder];
    };
    internals.handleFrom = ({ 0: token, 1: name, 2: isFolder }) => {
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
    const now = async (handle) => ask(`may\n${await idOf(handle)}`);
    // Whether it may be read: only one from a database may not.
    const seen = async (handle) => (factsOf(handle).token === undefined ? 'granted' : ask(`sees\n${await idOf(handle)}`));
    const mayRead = async (handle) => {
      const before = await seen(handle);
      return before === 'prompt' ? ask(`show\n${await idOf(handle)}`) : before;
    };
    // Asks the user if he has not said yes before.
    const mayWrite = async (handle) => {
      const before = await now(handle);
      return before === 'prompt' ? ask(`allow\n${await idOf(handle)}`) : before;
    };
    const needWrite = async (handle) => {
      if (await mayWrite(handle) !== 'granted') throw new DOMException('the user does not allow it', 'NotAllowedError');
    };

    class FileSystemHandle {
      constructor(key) { guardHeir(key); }
      get kind() { return factsOf(this).isFolder ? 'directory' : 'file'; }
      get name() { return factsOf(this).name; }
      async isSameEntry(other) {
        return factsOf(this) === factsOf(other) || await idOf(this) === await idOf(other);
      }
      async queryPermission(options = undefined) { return modeOf(options) === 'read' ? seen(this) : now(this); }
      async requestPermission(options = undefined) { return modeOf(options) === 'read' ? mayRead(this) : mayWrite(this); }
    }
    tag(FileSystemHandle);

    class FileSystemFileHandle extends FileSystemHandle {
      constructor(key) {
        guard(key);
        super(heir);
      }
      async getFile() {
        const { name } = factsOf(this);
        const id = await idOf(this);
        const { 0: numbers, 1: type } = parted(await ask(`file\n${id}`), '\n');
        const { 0: file, 1: size, 2: lastModified } = parted(numbers, ' ');
        return new (the('File'))(only, name, { file: [+file, 0, +size], type, lastModified: +lastModified });
      }
      async createWritable(options = undefined) {
        const keep = !!options?.keepExistingData;
        await needWrite(this);
        const swap = await ask(`start\n${await idOf(this)}\n${keep ? 1 : 0}`);
        return new FileSystemWritableFileStream(only, { swap, at: 0 });
      }
    }
    tag(FileSystemFileHandle);

    // The names after each other, so that a large folder is not in memory at once.
    async function* walk(handle, give) {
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
      const id = await idOf(handle);
      const get = (make) => ask(`child\n${id}\n${kind}${make}\n${name}`);
      if (!create) return handleOf(await get(0));
      try {
        return handleOf(await get(0));
      } catch (e) {
        if (e.name !== 'NotFoundError') throw e;
      }
      await needWrite(handle);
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
        const id = await idOf(this);
        await needWrite(this);
        await ask(`remove\n${id}\n${options?.recursive ? 1 : 0}\n${name}`);
      }
      async resolve(other) {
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
        : ArrayBuffer.isView(data) || data instanceof ArrayBuffer ? bytesOf(data) : native.encode(`${data}`);
      const { buffer, byteOffset, length } = bytes;
      for (let i = 0; i < length; i += PIECE) {
        await ask(`put\n${state.swap}\n${at + i}\n`, new Uint8Array(buffer, byteOffset + i, Math.min(PIECE, length - i)));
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
          await ask(`cut\n${state.swap}\n${to}`);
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
        super({
          __proto__: null,
          write: (chunk) => written(state, chunk),
          close: async () => { await ask(`end\n${state.swap}`); },
          abort: async () => { await ask(`drop\n${state.swap}`); },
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
      return pick(`open\n${options?.multiple ? 1 : 0}`);
    };
    const showSaveFilePicker = async (options = undefined) => {
      const { 0: end = '' } = endingsOf(options);
      let { suggestedName: name } = options ?? {};
      name = name === undefined || name === null ? 'Untitled' : `${name}`;
      if (apply(indexOf, name, ['.']) < 0) name += end;
      return (await pick(`save\n${apply(cut, name, [0, 500])}`))[0];
    };
    const showDirectoryPicker = async (options = undefined) => {
      const mode = modeOf(options);
      const { 0: folder } = await pick('folder');
      if (mode === 'readwrite') await needWrite(folder);
      return folder;
    };
    return {
      FileSystemHandle, FileSystemFileHandle, FileSystemDirectoryHandle, FileSystemWritableFileStream,
      showOpenFilePicker, showSaveFilePicker, showDirectoryPicker,
    };
  });
