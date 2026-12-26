
  // ===== prelude_url_pattern.js: `URLPattern` =====

  // Goes by the URL Pattern standard. A pattern becomes one regular expression for each part
  // of a URL.
  section('URLPattern', () => {
    const bad = (why) => { throw new TypeError(why); };
    const COMPONENTS = ['protocol', 'username', 'password', 'hostname', 'port', 'pathname', 'search', 'hash'];
    const SPECIAL = { __proto__: null, http: '80', https: '443', ws: '80', wss: '443', ftp: '21', file: '' };
    const matchesSpecial = (component) => listFind(Object.keys(SPECIAL), (name) => component.regexp.exec(name) !== null) !== undefined;
    const startsName = (c) => c !== undefined && /^[$_\p{ID_Start}]$/u.test(c);
    const inName = (c) => c !== undefined && /^[$_\u200c\u200d\p{ID_Continue}]$/u.test(c);
    const characterAt = (text, i) => (i < text.length ? String.fromCodePoint(text.codePointAt(i)) : undefined);
    const escapeRegexp = (text) => text.replace(/[.+*?^${}()[\]|/\\]/g, '\\$&');
    const escapePattern = (text) => text.replace(/[+*?:{}()\\]/g, '\\$&');

    // ----- what is in a pattern -----

    // A list of `{ type, index, value }`. If `strict`, a mistake is an error, else a token.
    const tokenize = (text, strict) => {
      const tokens = [];
      let i = 0;
      const add = (type, end, from = i, to = end) => {
        listPush(tokens, { type, index: i, value: text.slice(from, to) });
        i = end;
      };
      const wrong = (end, why) => (strict ? bad(why) : add('invalid-char', end));
      while (i < text.length) {
        const c = characterAt(text, i);
        const next = i + c.length;
        if (c === '*') add('asterisk', next);
        else if (c === '+' || c === '?') add('other-modifier', next);
        else if (c === '{') add('open', next);
        else if (c === '}') add('close', next);
        else if (c === '\\') {
          const after = characterAt(text, next);
          if (after === undefined) wrong(next, 'the pattern ends with a backslash');
          else add('escaped-char', next + after.length, next);
        } else if (c === ':') {
          let end = next;
          for (let n; (n = characterAt(text, end)) !== undefined && (end === next ? startsName(n) : inName(n));) end += n.length;
          if (end === next) wrong(next, 'a group has no name');
          else add('name', end, next);
        } else if (c === '(') {
          let depth = 1;
          let end = next;
          let why;
          while (end < text.length && depth > 0 && why === undefined) {
            const n = text[end];
            if (n > '\x7f') why = 'a regular expression has a character that is not ASCII';
            else if (end === next && n === '?') why = 'a regular expression starts with "?"';
            else if (n === '\\') {
              if (end + 1 >= text.length || text[end + 1] > '\x7f') why = 'a regular expression has a wrong backslash';
              end++;
            } else if (n === ')') depth--;
            else if (n === '(') {
              depth++;
              if (text[end + 1] !== '?') why = 'a regular expression has a group of its own';
            }
            end++;
          }
          if (why === undefined && depth > 0) why = 'a regular expression does not end';
          if (why === undefined && end === next + 1) why = 'a regular expression is empty';
          if (why !== undefined) wrong(next, why);
          else add('regexp', end, next, end - 1);
        } else add('char', next);
      }
      add('end', i);
      return tokens;
    };

    const parse = (text, { delimiter, prefix: ownPrefix }, encode) => {
      const tokens = tokenize(text, true);
      const segment = segmentOf(delimiter);
      const parts = [];
      const names = new Set();
      let at = 0;
      let pending = '';
      let unnamed = 0;
      const take = (type) => (tokens[at].type === type ? tokens[at++] : undefined);
      const need = (type) => take(type) ?? bad(`the pattern has a mistake at ${tokens[at].index}`);
      const takeRegexp = (name) => take('regexp') ?? (name === undefined ? take('asterisk') : undefined);
      const takeModifier = () => (take('other-modifier') ?? take('asterisk'))?.value ?? '';
      const takeText = () => {
        let out = '';
        for (let t; (t = take('char') ?? take('escaped-char')) !== undefined;) out += t.value;
        return out;
      };
      const flush = () => {
        if (pending === '') return;
        const value = encode(pending);
        pending = '';
        listPush(parts, { type: 'fixed', name: '', value, modifier: '', prefix: '', suffix: '' });
      };
      const add = (prefix, name, regexp, suffix, modifier) => {
        if (name === undefined && regexp === undefined && modifier === '') {
          pending += prefix;
          return;
        }
        flush();
        if (name === undefined && regexp === undefined) {
          if (prefix !== '') listPush(parts, { type: 'fixed', name: '', value: encode(prefix), modifier, prefix: '', suffix: '' });
          return;
        }
        let value = regexp === undefined ? segment : regexp.type === 'asterisk' ? '.*' : regexp.value;
        const type = value === segment ? 'segment' : value === '.*' ? 'full' : 'regexp';
        if (type !== 'regexp') value = '';
        const called = name === undefined ? `${unnamed++}` : name.value;
        if (names.has(called)) bad(`there are two groups ${called}`);
        names.add(called);
        listPush(parts, { type, name: called, value, modifier, prefix: encode(prefix), suffix: encode(suffix) });
      };
      while (at < tokens.length) {
        const char = take('char');
        const name = take('name');
        const regexp = takeRegexp(name);
        if (name !== undefined || regexp !== undefined) {
          let prefix = char?.value ?? '';
          if (prefix !== '' && prefix !== ownPrefix) {
            pending += prefix;
            prefix = '';
          }
          flush();
          add(prefix, name, regexp, '', takeModifier());
          continue;
        }
        const fixed = char ?? take('escaped-char');
        if (fixed !== undefined) {
          pending += fixed.value;
          continue;
        }
        if (take('open') !== undefined) {
          const prefix = takeText();
          const inner = take('name');
          const own = takeRegexp(inner);
          const suffix = takeText();
          need('close');
          add(prefix, inner, own, suffix, takeModifier());
          continue;
        }
        flush();
        need('end');
      }
      return parts;
    };
    const segmentOf = (delimiter) => `[^${escapeRegexp(delimiter)}]+?`;

    // ----- one part of a URL -----

    const compile = (text, encode, options) => {
      const { delimiter, prefix: ownPrefix, ignoreCase } = options;
      const segment = segmentOf(delimiter);
      const parts = parse(text, options, encode);
      const names = [];
      let source = '^';
      let pattern = '';
      let hasRegexp = false;
      for (let i = 0; i < parts.length; i++) {
        const { type, name, value, modifier, prefix, suffix } = parts[i];
        if (type === 'fixed') {
          source += modifier === '' ? escapeRegexp(value) : `(?:${escapeRegexp(value)})${modifier}`;
          pattern += modifier === '' ? escapePattern(value) : `{${escapePattern(value)}}${modifier}`;
          continue;
        }
        listPush(names, name);
        hasRegexp ||= type === 'regexp';
        const inner = type === 'segment' ? segment : type === 'full' ? '.*' : value;
        const repeats = modifier === '*' || modifier === '+';
        const { 0: before, 1: after } = [escapeRegexp(prefix), escapeRegexp(suffix)];
        if (before === '' && after === '') source += repeats ? `((?:${inner})${modifier})` : `(${inner})${modifier}`;
        else if (!repeats) source += `(?:${before}(${inner})${after})${modifier}`;
        else source += `(?:${before}((?:${inner})(?:${after}${before}(?:${inner}))*)${after})${modifier === '*' ? '?' : ''}`;

        // The pattern in its shortest form.
        const last = parts[i - 1];
        const next = parts[i + 1];
        const isNamed = !/^[0-9]/.test(name);
        let grouped = suffix !== '' || (prefix !== '' && prefix !== ownPrefix);
        if (!grouped && isNamed && type === 'segment' && modifier === '' && next !== undefined && next.prefix === '' && next.suffix === '') {
          grouped = next.type === 'fixed' ? inName(characterAt(next.value, 0)) : /^[0-9]/.test(next.name);
        }
        if (!grouped && prefix === '' && last?.type === 'fixed' && ownPrefix !== '' && last.value.endsWith(ownPrefix)) grouped = true;
        if (grouped) pattern += '{';
        pattern += escapePattern(prefix);
        if (isNamed) pattern += `:${name}`;
        if (type === 'regexp') pattern += `(${value})`;
        else if (type === 'segment') pattern += isNamed ? '' : `(${segment})`;
        else if (!isNamed && (last === undefined || last.type === 'fixed' || last.modifier !== '' || grouped || prefix !== '')) pattern += '*';
        else pattern += '(.*)';
        if (type === 'segment' && isNamed && suffix !== '' && inName(characterAt(suffix, 0))) pattern += '\\';
        pattern += escapePattern(suffix);
        if (grouped) pattern += '}';
        pattern += modifier;
      }
      let regexp;
      try {
        regexp = new RegExp(`${source}$`, ignoreCase ? 'vi' : 'v');
      } catch {
        bad('a regular expression is not valid');
      }
      return { pattern, regexp, names, hasRegexp };
    };

    // ----- the form that the parts of URLs have -----

    const dummy = () => new URL('https://dummy.test');
    const encoders = {
      __proto__: null,
      protocol(v) {
        if (v === '') return v;
        if (!/^[a-z][a-z0-9+.-]*$/i.test(v)) bad(`'${v}' is not a protocol`);
        return v.toLowerCase();
      },
      username(v) {
        const url = dummy();
        url.username = v;
        return url.username;
      },
      password(v) {
        const url = dummy();
        url.password = v;
        return url.password;
      },
      hostname(v) {
        if (v === '') return v;
        // These end a host.
        const end = v.search(/[/?#\\]/);
        if (end >= 0) v = v.slice(0, end);
        if (/[@:]/.test(v) && !v.startsWith('[')) bad(`'${v}' is not a host`);
        try {
          return new URL(`https://${v}`).hostname;
        } catch {
          return bad(`'${v}' is not a host`);
        }
      },
      address(v) {
        if (!/^[0-9a-f[\]:]*$/i.test(v)) bad(`'${v}' is not in an address`);
        return v.toLowerCase();
      },
      port(v, protocol) {
        if (v === '') return v;
        if (!/^[0-9]+/.test(v)) bad(`'${v}' is not a port`);
        const port = parseInt(v, 10);
        if (port > 65_535) bad(`'${v}' is not a port`);
        return SPECIAL[protocol] === `${port}` ? '' : `${port}`;
      },
      pathname(v) {
        if (v === '') return v;
        const url = dummy();
        const isWhole = v[0] === '/';
        url.pathname = isWhole ? v : `/-${v}`;
        return isWhole ? url.pathname : url.pathname.slice(2);
      },
      opaque(v) { return v === '' ? v : new URL(`data:${v.replace(/[?#]/g, (c) => (c === '?' ? '%3F' : '%23'))}`).pathname; },
      search(v) {
        const url = dummy();
        url.search = v;
        return url.search.slice(1);
      },
      hash(v) {
        const url = dummy();
        url.hash = v;
        return url.hash.slice(1);
      },
    };

    // A pattern in one string, split into those of the parts.
    const split = (text) => {
      const tokens = tokenize(text, false);
      const found = {};
      let state = 'init';
      let at = 0;
      // How far to go, and where this part of the URL begins.
      let step = 1;
      let start = 0;
      let depth = 0;
      let brackets = 0;
      let isSpecial = false;
      const is = (i, value) => {
        const t = tokens[i];
        return t !== undefined && t.value === value && (t.type === 'char' || t.type === 'escaped-char' || t.type === 'invalid-char');
      };
      const isSearch = () => {
        if (is(at, '?')) return true;
        if (tokens[at].value !== '?') return false;
        const before = tokens[at - 1]?.type;
        return before !== 'name' && before !== 'regexp' && before !== 'close' && before !== 'asterisk';
      };
      const string = () => text.slice(tokens[start].index, tokens[at].index);
      const order = ['protocol', 'authority', 'username', 'password', 'hostname', 'port', 'pathname', 'search', 'hash'];
      const go = (next, skip) => {
        if (state !== 'init' && state !== 'authority' && state !== 'done') found[state] = string();
        if (state !== 'init' && next !== 'done') {
          const { 0: from, 1: to } = [listIndexOf(order, state), listIndexOf(order, next)];
          if (from < 4 && to > 4) found.hostname ??= '';
          if (from < 6 && to > 6) found.pathname ??= isSpecial ? '/' : '';
          if (from < 7 && to > 7) found.search ??= '';
        }
        state = next;
        at += skip;
        start = at;
        step = 0;
      };
      const back = (next) => {
        at = start;
        step = 0;
        state = next;
      };
      // Where the parts from `pathname` on begin.
      const later = (from) => {
        if (from < 1 && is(at, '/')) go('pathname', 0);
        else if (from < 2 && isSearch()) go('search', 1);
        else if (is(at, '#')) go('hash', 1);
      };
      for (; at < tokens.length; at += step) {
        step = 1;
        const { type } = tokens[at];
        if (type === 'end') {
          if (state === 'init') {
            back('init');
            if (is(at, '#')) go('hash', 1);
            else if (isSearch()) go('search', 1);
            else go('pathname', 0);
            continue;
          }
          if (state === 'authority') {
            back('hostname');
            continue;
          }
          go('done', 0);
          break;
        }
        if (type === 'open') {
          depth++;
          continue;
        }
        if (depth > 0) {
          if (type !== 'close') continue;
          depth--;
        }
        if (state === 'init') {
          if (is(at, ':')) back('protocol');
        } else if (state === 'protocol') {
          if (!is(at, ':')) continue;
          isSpecial = matchesSpecial(compile(string(), encoders.protocol, plain));
          if (is(at + 1, '/') && is(at + 2, '/')) go('authority', 3);
          else go(isSpecial ? 'authority' : 'pathname', 1);
        } else if (state === 'authority') {
          if (is(at, '@')) back('username');
          else if (is(at, '/') || isSearch() || is(at, '#')) back('hostname');
        } else if (state === 'username' && is(at, ':')) go('password', 1);
        else if (state === 'username' || state === 'password') {
          if (is(at, '@')) go('hostname', 1);
        } else if (state === 'hostname') {
          if (is(at, '[')) brackets++;
          else if (is(at, ']')) brackets--;
          else if (is(at, ':') && brackets === 0) go('port', 1);
          else later(0);
        } else if (state === 'port') later(0);
        else if (state === 'pathname') later(1);
        else if (state === 'search') later(2);
      }
      if (found.hostname !== undefined) found.port ??= '';
      return found;
    };
    const plain = { delimiter: '', prefix: '', ignoreCase: false };

    // Fills up `init` from its base. For a URL, all parts are in their form afterwards.
    const complete = (init, isPattern) => {
      const out = {};
      const given = (name) => (init[name] === undefined ? undefined : `${init[name]}`);
      const text = (v) => (isPattern ? escapePattern(v) : v);
      const has = (count) => listFind(['protocol', 'hostname', 'port', 'pathname', 'search', 'hash'], (name, i) => i < count && given(name) !== undefined) !== undefined;
      let base;
      if (given('baseURL') !== undefined) {
        try {
          base = new URL(given('baseURL'));
        } catch {
          bad('the base is not a URL');
        }
        if (!has(1)) out.protocol = text(base.protocol.slice(0, -1));
        if (!isPattern && !has(3) && given('username') === undefined) {
          out.username = base.username;
          if (given('password') === undefined) out.password = base.password;
        }
        if (!has(2)) out.hostname = text(base.hostname);
        if (!has(3)) out.port = text(base.port);
        if (!has(4)) out.pathname = text(base.pathname);
        if (!has(5)) out.search = text(base.search.slice(1));
        if (!has(6)) out.hash = text(base.hash.slice(1));
      }
      for (const name of each(COMPONENTS)) {
        let v = given(name);
        if (v === undefined) continue;
        if (name === 'protocol' && v.endsWith(':')) v = v.slice(0, -1);
        if (name === 'search' && v[0] === '?' || name === 'hash' && v[0] === '#') v = v.slice(1);
        let encode = encoders[name];
        if (name === 'pathname') {
          const isAbsolute = v[0] === '/' || isPattern && (v.startsWith('\\/') || v.startsWith('{/'));
          if (base !== undefined && base.pathname[0] === '/' && !isAbsolute) {
            const path = text(base.pathname);
            v = path.slice(0, path.lastIndexOf('/') + 1) + v;
          }
          if ((out.protocol ?? '') !== '' && SPECIAL[out.protocol] === undefined) encode = encoders.opaque;
        }
        out[name] = isPattern ? v : encode(v, out.protocol);
      }
      return out;
    };

    class URLPattern {
      #parts = {};
      constructor(input = {}, base, options) {
        // `(input, options)` is there as well.
        if (base !== null && typeof base === 'object') { options = base; base = undefined; }
        const ignoreCase = !!options?.ignoreCase;
        let init = input;
        if (input === null || typeof input !== 'object') {
          init = split(`${input}`);
          if (base === undefined && init.protocol === undefined) bad('a pattern without a protocol needs a base');
          if (base !== undefined) init.baseURL = `${base}`;
        } else if (base !== undefined) bad('the base is given twice');
        const all = complete(init, true);
        for (const name of each(COMPONENTS)) all[name] ??= '*';
        if (SPECIAL[all.protocol] === all.port) all.port = '';
        const parts = this.#parts;
        for (const name of each(COMPONENTS)) {
          let encode = encoders[name];
          let how = plain;
          if (name === 'hostname') {
            how = { delimiter: '.', prefix: '', ignoreCase: false };
            if (/^(?:\[|\{\[|\\\[|:[^.]*\[)/.test(all.hostname)) encode = encoders.address;
          } else if (name === 'pathname') {
            if (matchesSpecial(parts.protocol)) how = { delimiter: '/', prefix: '/', ignoreCase };
            else {
              how = { ...plain, ignoreCase };
              encode = encoders.opaque;
            }
          } else if (name === 'search' || name === 'hash') how = { ...plain, ignoreCase };
          parts[name] = compile(all[name], (v) => encode(v), how);
        }
      }
      get protocol() { return this.#parts.protocol.pattern; }
      get username() { return this.#parts.username.pattern; }
      get password() { return this.#parts.password.pattern; }
      get hostname() { return this.#parts.hostname.pattern; }
      get port() { return this.#parts.port.pattern; }
      get pathname() { return this.#parts.pathname.pattern; }
      get search() { return this.#parts.search.pattern; }
      get hash() { return this.#parts.hash.pattern; }
      get hasRegExpGroups() { return listFind(COMPONENTS, (name) => this.#parts[name].hasRegexp) !== undefined; }
      test(input, base) { return this.#match(input, base) !== null; }
      exec(input, base) { return this.#match(input, base); }
      #match(input = {}, base) {
        const parts = this.#parts;
        const inputs = [input];
        let found;
        if (input !== null && typeof input === 'object') {
          if (base !== undefined) bad('the base is given twice');
          try {
            found = complete(input, false);
          } catch {
            return null;
          }
        } else {
          if (base !== undefined) listPush(inputs, `${base}`);
          let url;
          try {
            url = new URL(`${input}`, base);
          } catch {
            return null;
          }
          found = {
            protocol: url.protocol.slice(0, -1), username: url.username, password: url.password, hostname: url.hostname,
            port: url.port, pathname: url.pathname, search: url.search.slice(1), hash: url.hash.slice(1),
          };
        }
        const result = { inputs };
        for (const name of each(COMPONENTS)) {
          const text = found[name] ?? '';
          const { regexp, names } = parts[name];
          const match = regexp.exec(text);
          if (match === null) return null;
          const groups = {};
          for (let i = 0; i < names.length; i++) groups[names[i]] = match[i + 1];
          result[name] = { input: text, groups };
        }
        return result;
      }
    }
    tag(URLPattern);
    return { URLPattern };
  });
