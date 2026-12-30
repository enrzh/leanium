
  // ===== prelude_dom.js: elements, styles, observers, custom elements =====

  defineProperty(window, 'event', {
    get: presentEvent,
    set(value) { defineProperty(window, 'event', { value, writable: true, enumerable: true, configurable: true }); },
    enumerable: true,
    configurable: true,
  });
  const later = (f) => { setTimeout(f, 0); };
  const illegal = (name, parent, fields) => {
    const cls = parent ? { [name]: class extends parent { constructor(key = undefined) { guard(key); super(); } } }[name]
      : { [name]: class { constructor(key = undefined) { guardHeir(key); } } }[name];
    if (fields) recordFields(cls, fields);
    tag(cls, name);
    return cls;
  };

  // ----- CSS declarations -----

  // Splits at `separator` outside of strings, brackets and comments.
  const splitCss = (text, separator) => {
    const out = [];
    let depth = 0;
    let start = 0;
    for (let i = 0; i < text.length; i++) {
      const c = text[i];
      if (c === '"' || c === "'") {
        for (i++; i < text.length && text[i] !== c; i++) if (text[i] === '\\') i++;
      } else if (c === '/' && text[i + 1] === '*') i = cssEnd(text, i);
      else if (c === '\\') i++;
      else if (c === '(' || c === '[' || c === '{') depth++;
      else if (c === ')' || c === ']' || c === '}') {
        if (depth > 0) depth--;
        if (separator === '}' && c === '}' && depth === 0) {
          listPush(out, text.slice(start, i + 1));
          start = i + 1;
        }
      } else if (c === separator && depth === 0) {
        listPush(out, text.slice(start, i));
        start = i + 1;
      }
    }
    if (text.slice(start).trim()) listPush(out, text.slice(start));
    return out;
  };
  // Last code unit of a comment, string or escaped character.
  const cssEnd = (text, i) => {
    const c = text[i];
    if (c === '/') {
      const end = text.indexOf('*/', i + 2);
      return end < 0 ? text.length - 1 : end + 1;
    }
    if (c === '\\') return i + 1;
    for (i++; i < text.length; i++) {
      if (text[i] === c || text[i] === '\n' || text[i] === '\r' || text[i] === '\f') break;
      // CSS preprocesses CRLF as a single newline before consuming escapes.
      if (text[i] === '\\') i += text[i + 1] === '\r' && text[i + 2] === '\n' ? 2 : 1;
    }
    return i;
  };
  const stripComments = (text) => {
    if (!text.includes('/*')) return text;
    let out = '', start = 0;
    for (let i = 0; i < text.length; i++) {
      const c = text[i];
      if (c === '"' || c === "'" || c === '\\') i = cssEnd(text, i);
      else if (c === '/' && text[i + 1] === '*') {
        out += text.slice(start, i);
        i = cssEnd(text, i);
        start = i + 1;
      }
    }
    return out + text.slice(start);
  };
  // name -> [value, priority]; of `properties` as the block of a style has them,
  // see prelude_shorthands.js.
  const parseDeclarations = (text, properties = false) => {
    const map = new Map();
    for (const declaration of each(splitCss(text, ';'))) {
      // A comment can surround the property name, but cannot join two
      // identifiers. Ignore colons and semicolons inside comments.
      const comments = declaration.includes('/*');
      const colon = comments ? findCss(declaration, ':') : declaration.indexOf(':');
      if (colon < 1) continue;
      const start = comments ? skipCssTrivia(declaration, 0) : 0;
      const comment = comments ? declaration.indexOf('/*', start) : -1;
      const end = comment >= 0 && comment < colon ? comment : colon;
      if (end < colon && skipCssTrivia(declaration, end) !== colon) continue;
      let name = declaration.slice(start, end).trim();
      if (!name) continue;
      if (!name.startsWith('--')) name = name.toLowerCase();
      let value = stripComments(declaration.slice(colon + 1)).trim();
      let priority = '';
      const important = /\s*!\s*important$/i.exec(value);
      if (important) {
        value = value.slice(0, important.index);
        priority = 'important';
      }
      if (value === '' && !name.startsWith('--')) continue;
      if (properties) {
        name = ownName(name);
        value = checkedValue(name, value);
        if (value !== undefined) putDeclaration(map, name, value, priority, checkedValue, true);
        continue;
      }
      map.delete(name);
      map.set(name, [value, priority]);
    }
    return map;
  };
  const formatDeclarations = (map) => {
    let out = '';
    for (const { 0: name, 1: { 0: value, 1: priority } } of each(map)) out += `${out && ' '}${name}: ${value}${priority && ' !important'};`;
    return out;
  };

  // Not a literal here, as that would stay in memory with the function.
  const cssNames = () => native.cssNames().split(' ');
  const cssNameSet = () => (cssNameSet.set ??= new Set(each(cssNames())));

  // A value as CSSOM shows it, or `undefined` if the property does not take it.
  // Pages set the same few properties over and over: what the host has said is
  // kept, and of a length or a translation only its form, as the numbers in it
  // make no difference. Only numbers that are written as they are shown count.
  const NUMBERS = /(?<![\d.\w])(?<!-(?=0(?!\.)))(?:0|[1-9]\d{0,4})(?:\.\d?[1-9])?(?=px|%|deg|\))/g;
  const moving = /^(?:translate(?:3d|[XYZ])?|rotate|scale)\([^()]*\)$/;
  const known = new Map();
  const checkedValue = (name, value) => {
    if (value.length > 60) return native.cssValue(name, value);
    let form = value;
    const last = value.charCodeAt(value.length - 1);
    if (name === 'opacity') form = value.replace(/^(?:0(?:\.\d{0,4}[1-9])?|1)$/, '\0');
    else if (last === 41 ? name === 'transform' && moving.test(value) : !value.includes('(') && /\d(?:px|%)/.test(value)) {
      form = value.replace(NUMBERS, '\0');
      // `1px 1px` may be shown as `1px`, unlike `1px 2px`.
      if (last !== 41 && /(?:^| )(\d[\d.]*(?:px|%)) (?:.* )?\1(?: |$)/.test(value)) form = value;
    }
    let all = known.get(name);
    if (all === undefined) {
      if (known.size > 200 || name.startsWith('--')) return native.cssValue(name, value);
      known.set(copied(name), all = new Map());
    }
    const found = all.get(form);
    if (found !== undefined) return found === true ? value : found === null ? undefined : found;
    const text = native.cssValue(name, value);
    // Those with long numbers do not come again.
    if (form !== value ? text !== value : /\d{4}/.test(value)) return text;
    if (all.size > 50) all.clear();
    all.set(copied(form), text === value ? true : text ?? null);
    return text;
  };

  // The declarations of a `style` attribute, a CSS rule, or (read only) the
  // computed values of an element.
  // Names that stand for others, which are the ones a computed style lists.
  const shorthand = /^(?:all|animation|animation-range|background|background-position|border|border-(?:block|block-(?:color|end|start|style|width)|bottom|color|image|inline|inline-(?:color|end|start|style|width)|left|radius|right|style|top|width)|column-rule|columns|contain-intrinsic-size|container|corner-shape|flex|flex-flow|font|font-synthesis|font-variant|font-width|gap|grid|grid-(?:area|column|gap|row|template)|grid-(?:column|row)-gap|inset|inset-(?:block|inline)|interest-delay|line-clamp|list-style|margin|margin-(?:block|inline)|marker|mask|mask-(?:border|position)|offset|outline|overflow|overscroll-behavior|padding|padding-(?:block|inline)|page-break-(?:after|before|inside)|place-(?:content|items|self)|position-try|scroll-(?:margin|padding)(?:-block|-inline)?|scroll-timeline|text-box|text-decoration|text-emphasis|text-spacing|text-wrap|timeline-trigger|transition|view-timeline|white-space|word-wrap)$/;
  const styleClass = () => (the('CSSStyleDeclaration'), values.CSSStyleProperties);
  section('CSSStyleDeclaration CSSStyleProperties CSSPageDescriptors CSSFontFaceDescriptors CSSPositionTryDescriptors', () => {
    let longhands;
    // Numbers are names of properties too. They are made as far as someone has
    // asked for, since every declaration block shares them.
    let numbered = 0;
    const number = (n) => {
      for (; numbered < n; numbered++) {
        const i = numbered;
        defineProperty(CSSStyleDeclaration.prototype, i, { get() { return this.item(i) || undefined; }, configurable: true });
      }
      return n;
    };
    class CSSStyleDeclaration {
      #source; #text = null; #map; #computed;
      constructor(key = undefined, source = undefined, computed = false) {
        guardHeir(key);
        this.#source = source;
        this.#computed = computed;
      }
      #read() {
        const text = this.#computed ? '' : this.#source.read();
        if (text !== this.#text) {
          this.#map = this.#parse(text);
          this.#text = text;
        }
        return this.#map;
      }
      // Descriptors, as in `@font-face`, are not properties.
      #parse(text) {
        const { loose } = this.#source;
        const map = parseDeclarations(text, !loose);
        if (typeof loose === 'function') {
          for (const { 0: name, 1: one } of each(map)) {
            const value = one[1] ? undefined : loose(name, one[0]);
            if (value === undefined) map.delete(name);
            else one[0] = value;
          }
        }
        return map;
      }
      #names() {
        if (this.#source.nothing) return [];
        return this.#computed ? longhands ??= listSort(listFilter(cssNames(), (name) => name[0] !== '-' && !shorthand.test(name))) : [...each(this.#read().keys())];
      }
      #write(map) {
        this.#map = map;
        this.#text = formatStyle(map, checkedValue);
        this.#source.write(this.#text);
      }
      getPropertyValue(name) {
        need(arguments, 1);
        name = this.#name(name);
        if (this.#computed) return this.#source.value(name);
        return this.#declared(name)?.[0] ?? '';
      }
      // Properties with several names are kept under one.
      #name(name) {
        name = `${name}`;
        if (name.startsWith('--')) return name;
        name = name.toLowerCase();
        return this.#computed || this.#source.loose ? name : ownName(name);
      }
      // `[value, priority]` of a declaration, also of a shorthand that is kept
      // as its longhands.
      #declared(name) {
        const map = this.#read();
        const one = map.get(name);
        const names = one === undefined && longhandsOf(name);
        return names ? joinShorthand(map, name, names, checkedValue) ?? undefined : one;
      }
      getPropertyPriority(name) {
        need(arguments, 1);
        name = this.#name(name);
        const map = this.#read();
        const names = map.has(name) ? null : longhandsOf(name);
        // Also if they do not make up a value.
        if (names) return listEvery(names, (long) => map.get(long)?.[1] === 'important') ? 'important' : '';
        return map.get(name)?.[1] ?? '';
      }
      setProperty(name, value, priority = '') {
        need(arguments, 2);
        if (this.#computed) throw new DOMException('computed styles are read-only', 'NoModificationAllowedError');
        name = this.#name(name);
        value = value === null ? '' : `${value}`.trim();
        priority = priority === null ? '' : `${priority}`.toLowerCase();
        if (value === '') return void this.removeProperty(name);
        if (priority !== '' && priority !== 'important') return;
        if (value.includes(';') && splitCss(value, ';').length > 1 || value.includes('!') && /!\s*important$/i.test(value)) return;
        const { loose } = this.#source;
        if (!loose) value = checkedValue(name, value);
        else if (typeof loose === 'function') value = priority ? undefined : loose(name, value);
        if (value === undefined) return;
        const map = this.#read();
        if (!loose) {
          if (putDeclaration(map, name, value, priority, checkedValue, false)) this.#write(map);
          return;
        }
        const old = map.get(name);
        if (old !== undefined && old[0] === value && old[1] === priority) return;
        map.set(name, [value, priority]);
        this.#write(map);
      }
      removeProperty(name) {
        need(arguments, 1);
        if (this.#computed) throw new DOMException('computed styles are read-only', 'NoModificationAllowedError');
        name = this.#name(name);
        const map = this.#read();
        const old = this.#declared(name)?.[0] ?? '';
        if (this.#source.loose ? map.delete(name) : dropDeclaration(map, name)) this.#write(map);
        return old;
      }
      get cssText() { return formatStyle(this.#read(), checkedValue); }
      set cssText(text) {
        if (this.#computed) throw new DOMException('computed styles are read-only', 'NoModificationAllowedError');
        this.#write(this.#parse(`${text}`));
      }
      get length() { return number(this.#computed ? this.#names().length : this.#read().size); }
      get parentRule() { return this.#source.rule ?? null; }
      item(index) {
        need(arguments, 1);
        return this.#names()[index >>> 0] ?? '';
      }
    }
    // As any interface with numbers and a length has it.
    defineProperty(CSSStyleDeclaration.prototype, Symbol.iterator, { value: Array.prototype.values, writable: true, configurable: true });
    number(8);
    tag(CSSStyleDeclaration);
    const heirOf = (name) => {
      const made = { [name]: class extends CSSStyleDeclaration {
        constructor(key = undefined, ...rest) { guard(key); super(heir, ...each(rest)); }
      } }[name];
      tag(made);
      return made;
    };
    const property = (name) => ({
      get() { return this.getPropertyValue(name); },
      set(value) { this.setProperty(name, value); },
      enumerable: true,
      configurable: true,
    });
    const fill = ({ prototype }, names) => {
      // V8 keeps what the object was like before each of hundreds of names, together megabytes,
      // unless it is a table by then: that is what becomes of one that has lost something.
      // Defined, as an assignment would heed what a page has put on `Object.prototype`.
      defineProperty(prototype, 'first', { value: 0, writable: true, enumerable: true, configurable: true });
      defineProperty(prototype, 'last', { value: 0, writable: true, enumerable: true, configurable: true });
      delete prototype.first;
      delete prototype.last;
      for (const name of each(names)) {
        const accessor = property(name);
        const camel = name.replace(/-([a-z])/g, (_, c) => c.toUpperCase());
        defineProperty(prototype, name, accessor);
        if (camel !== name) defineProperty(prototype, camel, accessor);
        if (name[0] === '-') defineProperty(prototype, camel[0].toLowerCase() + camel.slice(1), accessor);
      }
    };
    const CSSStyleProperties = heirOf('CSSStyleProperties');
    fill(CSSStyleProperties, cssNames());
    defineProperty(CSSStyleDeclaration.prototype, 'cssFloat', property('float'));
    const CSSPageDescriptors = heirOf('CSSPageDescriptors');
    fill(CSSPageDescriptors, 'margin margin-top margin-right margin-bottom margin-left size page-orientation marks bleed'.split(' '));
    const CSSFontFaceDescriptors = heirOf('CSSFontFaceDescriptors');
    fill(CSSFontFaceDescriptors, ('src font-family font-style font-weight font-stretch font-width font-size-adjust size-adjust unicode-range '
      + 'font-feature-settings font-variation-settings font-named-instance font-display font-language-override ascent-override '
      + 'descent-override line-gap-override').split(' '));
    const CSSPositionTryDescriptors = heirOf('CSSPositionTryDescriptors');
    fill(CSSPositionTryDescriptors, listFilter(cssNames(), (name) => /^(?:margin|inset|top$|right$|bottom$|left$|(?:min-|max-)?(?:width|height|(?:block|inline)-size)$|(?:align|justify|place)-self$|position-a)/.test(name)));
    return { CSSStyleDeclaration, CSSStyleProperties, CSSPageDescriptors, CSSFontFaceDescriptors, CSSPositionTryDescriptors };
  });
  // What `@page` takes.
  const pageDescriptor = (name, value) => {
    const lower = value.toLowerCase();
    switch (name) {
      case 'size': {
        const parts = lower.split(/\s+/);
        const turned = listFilter(parts, (v) => v === 'portrait' || v === 'landscape');
        const paper = listFilter(parts, (v) => /^(?:a[345]|b[45]|jis-b[45]|letter|legal|ledger)$/.test(v));
        if (lower === 'auto') return lower;
        if (turned.length < 2 && paper.length < 2 && turned.length + paper.length === parts.length) return [...each(paper), ...each(turned)].join(' ');
        if (parts.length > 2 || listSome(parts, (v) => /^-|%/.test(v) || checkedValue('margin-top', v) === undefined || v === 'auto')) return undefined;
        return parts[0] === parts[1] ? parts[0] : lower;
      }
      case 'page-orientation': return /^(?:upright|rotate-left|rotate-right)$/.test(lower) ? lower : undefined;
      case 'marks': return /^(?:none|crop|cross|crop cross|cross crop)$/.test(lower) ? lower : undefined;
      case 'bleed': return lower === 'auto' ? lower : checkedValue('margin-top', value);
    }
    return /^margin(?:-top|-right|-bottom|-left)?$/.test(name) ? checkedValue(name, value) : undefined;
  };

  const styles = new WeakMap();
  const styleOf = (element) => {
    let style = styles.get(element);
    if (style === undefined) {
      style = new (styleClass())(only, {
        read: () => ownAttr(element, 'style') ?? '',
        write: (text) => native.setStyle(element, text),
      });
      styles.set(element, style);
    }
    return style;
  };
  // The name of a pseudo-element that has a computed style, from a selector.
  const pseudoName = (selector) => {
    if (/^::view-transition(?:-(?:group|image-pair|old|new)\([\w-]+\))?$/.test(selector)) return selector.slice(2);
    const { 0: whole, 1: written } = /^::?((?:[\w-]|\\[0-9a-f]{1,6}[ \t\n\f\r]?|\\[^\n\f\r0-9a-f])+)$/i.exec(selector) ?? [];
    if (whole === undefined) return null;
    const name = written.replace(/\\(?:([0-9a-f]{1,6})[ \t\n\f\r]?|(.))/gi, (_, hex, one) => {
      const code = hex === undefined ? 0 : parseInt(hex, 16);
      return hex === undefined ? one : code > 0 && code < 128 ? String.fromCharCode(code) : '\ufffd';
    }).toLowerCase();
    // Four have been there for longer, with one colon.
    if (/^(?:before|after|first-line|first-letter)$/.test(name)) return name;
    return whole[1] === ':' && /^(?:marker|backdrop|placeholder|selection|file-selector-button|target-text|grammar-error|spelling-error)$/.test(name) ? name : null;
  };
  const getComputedStyle = (element, pseudo = undefined) => {
    if (!isElement(element)) throw new TypeError("parameter 1 is not of type 'Element'");
    // Without a colon it does not count; what is no pseudo-element has no values.
    const selector = pseudo === undefined || pseudo === null ? '' : `${pseudo}`;
    if (selector[0] !== ':') return new (styleClass())(only, { value: (name) => native.computed(element, name) ?? '' }, true);
    const which = pseudoName(selector);
    if (which === null) return new (styleClass())(only, { value: () => '', nothing: true }, true);
    return new (styleClass())(only, { value: (name) => native.computed(element, `::${which} ${name}`) ?? '' }, true);
  };

  // ----- style sheets -----

  // Skip trivia only at token boundaries. Removing comments from the
  // whole prelude would join names in selectors and property names.
  const skipCssTrivia = (text, i) => {
    while (i < text.length) {
      if (/\s/.test(text[i])) i++;
      else if (text[i] === '/' && text[i + 1] === '*') i = cssEnd(text, i) + 1;
      else break;
    }
    return i;
  };

  // The rules in the text of a sheet or a block, as text: at-rules end with a
  // semicolon or a block. With `list`, declarations between them are told
  // apart: `[text, whether it is a rule]`.
  const splitRules = (text, declarations) => {
    const out = [];
    let depth = 0;
    let start = 0;
    let at = false;
    let custom = false;
    let first = true;
    const push = (end, block) => {
      const part = text.slice(start, end).trim();
      if (part !== '' && part !== ';') listPush(out, declarations ? [part, block] : part);
      start = end;
      first = true;
      at = false;
    };
    for (let i = 0; i < text.length; i++) {
      const c = text[i];
      // Keep internal comments for the selector parser: two names must
      // not become one. Leading comments belong to no rule.
      if (c === '/' && text[i + 1] === '*') {
        i = cssEnd(text, i);
        if (first) start = i + 1;
        continue;
      }
      if (first && !/\s/.test(c)) {
        first = false;
        at = c === '@';
        custom = false;
        if (declarations && text.startsWith('--', i)) {
          const prefix = /^\s*--[\w-]*\s*/.exec(text.slice(start, start + 200));
          if (prefix && prefix[0].length < 200) {
            custom = text[skipCssTrivia(text, start + prefix[0].length)] === ':';
          }
        }
      }
      if (c === '"' || c === "'" || c === '\\') i = cssEnd(text, i);
      else if (c === '(' || c === '[' || c === '{') depth++;
      else if (c === ')' || c === ']' || c === '}') {
        if (depth > 0) depth--;
        if (c === '}' && depth === 0 && !custom) push(i + 1, true);
      } else if (c === ';' && depth === 0 && (at || declarations)) push(i + 1, at);
    }
    push(text.length, at || depth > 0);
    // Whether everything was closed.
    out.closed = depth === 0;
    return out;
  };
  // The first of these characters outside of strings and brackets, or -1.
  const findCss = (text, wanted) => {
    let depth = 0;
    for (let i = 0; i < text.length; i++) {
      const c = text[i];
      if (depth === 0 && wanted.includes(c)) return i;
      if (c === '"' || c === "'" || c === '\\' || (c === '/' && text[i + 1] === '*')) i = cssEnd(text, i);
      else if (c === '(' || c === '[') depth++;
      else if ((c === ')' || c === ']') && depth > 0) depth--;
    }
    return -1;
  };
  const oneSpace = (text) => text.trim().replace(/\s+/g, ' ');
  // One query as it is shown; those that are none are `not all`.
  const mediaQuery = (text) => {
    let form = '';
    let depth = 0;
    let out = '';
    text = oneSpace(stripComments(text));
    for (let i = 0; i < text.length; i++) {
      const c = text[i];
      if (c === '(') { if (depth++ === 0) form += '()'; } else if (c === ')') { if (depth-- === 0) return 'not all'; } else if (depth === 0) form += c;
    }
    if (depth !== 0) return 'not all';
    const word = '(?!(?:and|or|not|only|layer)\\b)[a-z-][\\w-]*';
    if (!new RegExp(`^(?:(?:not |only )?${word}(?: and (?:not )?\\(\\)(?: and \\(\\))*)?|(?:not )?\\(\\)|\\(\\)(?: and \\(\\))+|\\(\\)(?: or \\(\\))+)$`, 'i').test(form)) return 'not all';
    out = text.replace(/--[\w-]+|[A-Z]+/g, (m) => (m[0] === '-' ? m : m.toLowerCase()));
    return out.replace(/\(\s+/g, '(').replace(/\s+\)/g, ')').replace(/\s*:\s*/g, ': ').replace(/\s*([<>]=?|=)\s*/g, ' $1 ');
  };
  let fillMedia;
  section('MediaList', () => {
    class MediaList {
      #list = []; #changed;
      constructor(key = undefined, text = undefined, changed = undefined) {
        guard(key);
        this.#changed = changed;
        this.#set(listMap(splitCss(`${text ?? ''}`, ','), mediaQuery));
      }
      // The numbers are its own properties, as few lists ever change.
      #set(list) {
        const old = this.#list.length;
        this.#list = list;
        listEach(list, (value, i) => defineProperty(this, i, { value, enumerable: true, configurable: true }));
        for (let i = list.length; i < old; i++) delete this[i];
      }
      get mediaText() { return this.#list.join(', '); }
      set mediaText(text) {
        this.#set(listMap(splitCss(text === null ? '' : `${text}`, ','), mediaQuery));
        this.#changed();
      }
      get length() { return this.#list.length; }
      item(index) {
        need(arguments, 1);
        return this.#list[index >>> 0] ?? null;
      }
      appendMedium(medium) {
        need(arguments, 1);
        const made = listMap(splitCss(`${medium}`, ','), mediaQuery);
        if (made.length !== 1 || this.#list.includes(made[0])) return;
        this.#set([...each(this.#list), made[0]]);
        this.#changed();
      }
      deleteMedium(medium) {
        need(arguments, 1);
        const made = listMap(splitCss(`${medium}`, ','), mediaQuery);
        if (made.length !== 1) return;
        const rest = listFilter(this.#list, (m) => m !== made[0]);
        if (rest.length === this.#list.length) throw new DOMException('there is no such medium', 'NotFoundError');
        this.#set(rest);
        this.#changed();
      }
      toString() { return this.mediaText; }
      static {
        fillMedia = (media, text) => media.#set(listMap(splitCss(text, ','), mediaQuery));
      }
    }
    defineProperty(MediaList.prototype, Symbol.iterator, { value: Array.prototype.values, writable: true, configurable: true });
    tag(MediaList);
    return { MediaList };
  });
  const mediaList = (text, changed) => new (the('MediaList'))(only, text, changed);
  section('CSSRule CSSStyleRule CSSGroupingRule CSSConditionRule CSSMediaRule CSSSupportsRule CSSContainerRule CSSScopeRule '
    + 'CSSLayerBlockRule CSSLayerStatementRule CSSStartingStyleRule CSSImportRule CSSFontFaceRule CSSPageRule CSSKeyframesRule '
    + 'CSSKeyframeRule CSSPropertyRule CSSNamespaceRule CSSNestedDeclarations '
    + 'CSSMarginRule CSSCounterStyleRule CSSFontPaletteValuesRule CSSPositionTryRule CSSViewTransitionRule StyleSheet CSSStyleSheet', () => {
    // What a rule is made of: kind, prelude, body (the text in its block),
    // parent, sheet, source (its text as long as script has not changed it)
    // and, once asked for, rules and style.
    let of;
    let setOwner;
    const detach = (rule) => setOwner(rule, null, null);
    const changed = (s) => {
      for (let r = s; r; r = r.parent && of(r.parent)) r.source = null;
      const root = s.sheet;
      if (root) internals.rewriteSheet(root);
    };
    const declarations = (s) => s.style ??= new (the({ page: 'CSSPageDescriptors', 'font-face': 'CSSFontFaceDescriptors', 'position-try': 'CSSPositionTryDescriptors' }[s.kind] ?? 'CSSStyleProperties'))(only, {
      rule: s.rule,
      loose: s.kind === 'page' ? pageDescriptor : s.kind === 'font-face',
      read: () => s.body,
      write: (t) => { s.body = t; changed(s); },
    });
    const rulesOf = (s) => {
      if (s.rules) return s.rules;
      const list = [];
      if (s.nests) {
        // Declarations of a style rule are its own until the first rule.
        let own = '';
        let loose = '';
        const flush = () => {
          if (loose !== '') listPush(list, new classes.CSSNestedDeclarations(heir, { kind: 'nested', prelude: '', body: loose }, s.rule, s.sheet));
          loose = '';
        };
        for (const { 0: text, 1: block } of each(splitRules(s.body, true))) {
          if (!block) {
            if (s.kind === 'page' || (list.length === 0 && s.kind === 'style')) own += text;
            else loose += text;
            continue;
          }
          const made = parse(text, s.rule, s.sheet, true);
          if (made) {
            flush();
            listPush(list, made);
          }
        }
        flush();
        if (s.kind === 'style' || s.kind === 'page') s.body = own;
      } else {
        for (const text of each(splitRules(s.body))) {
          const made = parse(text, s.rule, s.sheet, false);
          if (made) listPush(list, made);
        }
        s.body = '';
      }
      return s.rules = asList('CSSRuleList', list);
    };
    const block = (header, rules, style = '') => {
      const lines = listMap(rules, (r) => `\n  ${r.cssText}`).join('');
      return `${header} {${style && `\n  ${style}`}${lines}\n}`;
    };
    const plainBlock = (header, style) => `${header} { ${style && `${style} `}}`;
    class CSSRule {
      #s;
      constructor(key = undefined, s = undefined, parent = undefined, sheet = undefined) {
        guardHeir(key);
        this.#s = s;
        s.rule = this;
        s.parent = parent;
        s.depth = parent ? of(parent).depth + 1 : 0;
        s.sheet = sheet;
      }
      get type() { return { style: 1, import: 3, media: 4, 'font-face': 5, page: 6, keyframes: 7, keyframe: 8, margin: 9, namespace: 10, 'counter-style': 11, supports: 12 }[this.#s.kind] ?? 0; }
      get parentRule() { return this.#s.parent; }
      get parentStyleSheet() { return this.#s.sheet; }
      get cssText() {
        const s = this.#s;
        const { kind, prelude } = s;
        switch (kind) {
          case 'style': {
            const rules = rulesOf(s);
            const style = declarations(s).cssText;
            return rules.length ? block(prelude, rules, style) : plainBlock(prelude, style);
          }
          case 'nested': return declarations(s).cssText;
          case 'page': {
            const rules = listMap(rulesOf(s), (r) => `${r.cssText} `).join('');
            const style = declarations(s).cssText;
            return `@page ${prelude && `${prelude} `}{ ${style && `${style} `}${rules}}`;
          }
          case 'counter-style': case 'font-palette-values': case 'view-transition': return plainBlock(`@${kind}${prelude && ` ${prelude}`}`, formatDeclarations(parseDeclarations(s.body)));
          case 'position-try': return plainBlock(`@${kind} ${prelude}`, declarations(s).cssText);
          case 'margin': return plainBlock(`@${prelude}`, declarations(s).cssText);
          case 'font-face': case 'keyframe': return plainBlock(kind === 'keyframe' ? prelude : `@${kind}${prelude && ` ${prelude}`}`, declarations(s).cssText);
          case 'property': return plainBlock(`@property ${prelude}`, formatDeclarations(parseDeclarations(s.body)));
          case 'namespace': return `@namespace ${s.prefix && `${s.prefix} `}url(${JSON.stringify(s.href)});`;
          case 'layer-statement': return `@layer ${prelude};`;
          case 'import': return `@import url(${JSON.stringify(s.href)})${s.layer === null ? '' : s.layer ? ` layer(${s.layer})` : ' layer'}${s.supports === null ? '' : ` supports(${s.supports})`}${s.media.length ? ` ${s.media.mediaText}` : ''};`;
          case 'other': return s.source ?? '';
          default: return block(`@${kind}${this.#header()}`, rulesOf(s));
        }
      }
      set cssText(v) { this.#s; }
      #header() {
        const { kind, prelude, media, from, to } = this.#s;
        if (kind === 'media') return ` ${media.mediaText}`;
        if (kind === 'scope') return `${from === null ? '' : ` (${from})`}${to === null ? '' : ` to (${to})`}`;
        return prelude && ` ${prelude}`;
      }
      static {
        of = (rule) => rule.#s;
        setOwner = (rule, parent, sheet) => {
          const s = rule.#s;
          s.parent = parent;
          s.sheet = sheet;
          for (const r of each(s.rules ?? [])) setOwner(r, rule, sheet);
        };
        // What goes into the text of the sheet.
        internals.ruleText = (rule) => rule.#s.source ?? rule.cssText;
      }
    }
    constants(CSSRule, '- STYLE_RULE CHARSET_RULE IMPORT_RULE MEDIA_RULE FONT_FACE_RULE PAGE_RULE KEYFRAMES_RULE '
      + 'KEYFRAME_RULE MARGIN_RULE NAMESPACE_RULE COUNTER_STYLE_RULE SUPPORTS_RULE - FONT_FEATURE_VALUES_RULE');

    // A new rule for a list, or an exception.
    const insert = (rules, text, index, parent, sheet, nests) => {
      index >>>= 0;
      if (index > rules.length) throw new DOMException('the index is out of range', 'IndexSizeError');
      const clean = `${text}`;
      const parts = splitRules(clean, nests && clean[skipCssTrivia(clean, 0)] !== '@' && findCss(clean, '{') < 0);
      let made = null;
      if (parts.length === 1 && typeof parts[0] === 'string') made = parse(parts[0], parent, sheet, nests);
      else if (nests && parts.length > 0 && listEvery(parts, (p) => typeof p !== 'string' && !p[1]) && parseDeclarations(clean).size > 0) {
        made = new classes.CSSNestedDeclarations(heir, { kind: 'nested', prelude: '', body: clean }, parent, sheet);
      }
      if (made === null) throw new DOMException('the rule cannot be parsed', 'SyntaxError');
      const kindAt = (i) => (rules[i] ? of(rules[i]).kind : '');
      const early = (kind) => kind === 'import' || kind === 'layer-statement';
      const { kind } = of(made);
      const wrong = kind === 'import' ? parent || listSome(listSlice(rules, 0, index), (r) => !early(of(r).kind))
        : parent ? kind === 'namespace'
          : kind === 'namespace' ? listSome(listSlice(rules, index), (r) => of(r).kind === 'import') || listSome(listSlice(rules, 0, index), (r) => !early(of(r).kind) && of(r).kind !== 'namespace')
            : !early(kind) && (kindAt(index) === 'import' || kindAt(index) === 'namespace');
      if (wrong) throw new DOMException('the rule may not be there', 'HierarchyRequestError');
      if (kind === 'namespace' && listSome(rules, (r) => !early(of(r).kind) && of(r).kind !== 'namespace')) {
        throw new DOMException('there are other rules already', 'InvalidStateError');
      }
      listSplice(rules, index, 0, made);
      // Append the same isolated source as a full rewrite. A trailing
      // comment ending at EOF would otherwise swallow the next append.
      return [index, parent ? null : internals.ruleText(made)];
    };
    const remove = (rules, index) => {
      index >>>= 0;
      if (index >= rules.length) throw new DOMException('the index is out of range', 'IndexSizeError');
      detach(rules[index]);
      listSplice(rules, index, 1);
    };
    const holdsRules = (cls) => define(cls.prototype, {
      get cssRules() { return rulesOf(of(this)); },
      insertRule(text, index = 0) {
        need(arguments, 1);
        const s = of(this);
        const { 0: at } = insert(rulesOf(s), text, index, this, s.sheet, s.nests);
        changed(s);
        return at;
      },
      deleteRule(index) {
        const s = of(this);
        remove(rulesOf(s), index);
        changed(s);
      },
    });
    const hasStyle = (cls) => define(cls.prototype, {
      get style() {
        const s = of(this);
        if (s.kind === 'style' || s.kind === 'page') rulesOf(s);
        return declarations(s);
      },
      set style(text) { this.style.cssText = text; },
    });
    const classes = {};
    const cls = (name, parent, members) => {
      const made = { [name]: class extends parent {} }[name];
      if (members) define(made.prototype, members);
      tag(made, name);
      return classes[name] = made;
    };
    tag(CSSRule);
    classes.CSSRule = CSSRule;
    const setSelector = (rule, text) => {
      const s = of(rule);
      const selector = native.selectorText(`${text}`, s.parent !== null);
      if (selector === undefined || selector === s.prelude) return;
      s.prelude = selector;
      changed(s);
    };
    const grouping = cls('CSSGroupingRule', CSSRule);
    cls('CSSStyleRule', CSSRule, {
      get selectorText() { return of(this).prelude; },
      set selectorText(v) { setSelector(this, v); },
    });
    const condition = cls('CSSConditionRule', grouping, {
      get conditionText() { return of(this).media?.mediaText ?? of(this).prelude; },
    });
    cls('CSSMediaRule', condition, {
      get media() { return of(this).media; },
      set media(v) { of(this).media.mediaText = v; },
    });
    cls('CSSSupportsRule', condition);
    cls('CSSContainerRule', condition, {
      get containerName() { return /^(?!(?:not|and|or)\b)[\w-]+(?=\s|$)/i.exec(of(this).prelude)?.[0] ?? ''; },
      get containerQuery() { return of(this).prelude.slice(this.containerName.length).trim(); },
    });
    cls('CSSScopeRule', grouping, { get start() { return of(this).from; }, get end() { return of(this).to; } });
    cls('CSSLayerBlockRule', grouping, { get name() { return of(this).prelude; } });
    cls('CSSStartingStyleRule', grouping);
    cls('CSSLayerStatementRule', CSSRule, { get nameList() { return freeze(of(this).prelude.split(', ')); } });
    cls('CSSImportRule', CSSRule, {
      get href() { return of(this).href; },
      get media() { return of(this).media; },
      set media(v) { of(this).media.mediaText = v; },
      get layerName() { return of(this).layer; },
      get supportsText() { return of(this).supports; },
      get styleSheet() { return null; },
    });
    cls('CSSFontFaceRule', CSSRule);
    const pageSelector = (text) => {
      const all = listMap(splitCss(stripComments(text), ','), (one) => {
        const { 1: name, 2: rest } = /^\s*((?!auto\b)-?[_a-z\x80-\uffff][\w\x80-\uffff-]*)?((?::(?:left|right|first|blank))*)\s*$/i.exec(one) ?? [];
        return rest === undefined || (!name && rest === '') ? null : (name ?? '') + rest.toLowerCase();
      });
      return all.includes(null) || (all.length === 0 && text.trim() !== '') ? null : all.join(', ');
    };
    cls('CSSPageRule', grouping, {
      get selectorText() { return of(this).prelude; },
      set selectorText(v) {
        const s = of(this);
        const text = pageSelector(`${v}`);
        if (text === null || text === s.prelude) return;
        s.prelude = text;
        changed(s);
      },
    });
    cls('CSSMarginRule', CSSRule, { get name() { return of(this).prelude; } });
    cls('CSSKeyframeRule', CSSRule, {
      get keyText() { return of(this).prelude; },
      set keyText(v) {
        const s = of(this);
        const text = keyframe(`${v}`);
        if (text === null) throw new DOMException('that is no place in an animation', 'SyntaxError');
        s.prelude = text;
        changed(s);
      },
    });
    cls('CSSKeyframesRule', CSSRule, {
      [Symbol.iterator]() { return apply(A.values, rulesOf(of(this)), []); },
      get name() { return of(this).prelude; },
      set name(v) { of(this).prelude = `${v}`; changed(of(this)); },
      get cssRules() { return rulesOf(of(this)); },
      get length() { return this.cssRules.length; },
      appendRule(text) {
        const s = of(this);
        const made = parse(stripComments(`${text}`), this, s.sheet, false);
        if (made) listPush(rulesOf(s), made), changed(s);
      },
      findRule(key) { return listFindLast(rulesOf(of(this)), (r) => r.keyText === keyframe(`${key}`)) ?? null; },
      deleteRule(key) {
        const s = of(this);
        const rules = rulesOf(s);
        // findRule already selects the last matching rule by key.
        const i = listIndexOf(rules, this.findRule(key));
        if (i >= 0) remove(rules, i), changed(s);
      },
    });
    const descriptor = (rule, name) => parseDeclarations(of(rule).body).get(name)?.[0];
    cls('CSSPropertyRule', CSSRule, {
      get name() { return of(this).prelude; },
      get syntax() { return descriptor(this, 'syntax')?.replace(/^(["'])(.*)\1$/, '$2') ?? ''; },
      get inherits() { return descriptor(this, 'inherits') === 'true'; },
      get initialValue() { return descriptor(this, 'initial-value') ?? null; },
    });
    // Descriptors as properties: `name=descriptor`, or the same in kebab case.
    const describes = (name, list, writable) => {
      const { prototype } = classes[name];
      for (const item of each(list.split(' '))) {
        const key = item.replace(/[A-Z]/g, (c) => `-${c.toLowerCase()}`);
        accessor(prototype, item, function get() { return descriptor(this, key) ?? ''; }, writable && function set(v) {
          const s = of(this);
          const all = parseDeclarations(s.body);
          const made = parseDeclarations(`${key}: ${v}`).values().next().value;
          if (made === undefined || made[1] !== '' || splitCss(`${v}`, ';').length !== 1) return;
          all.set(key, made);
          s.body = formatDeclarations(all);
          changed(s);
        });
      }
    };
    const setName = (rule, v) => {
      if (!isIdent(v = `${v}`) || /^(?:none|decimal|disc|square|circle|disclosure-(?:open|closed)|initial|inherit|unset|revert|revert-layer|default)$/i.test(v)) return;
      of(rule).prelude = v;
      changed(of(rule));
    };
    cls('CSSCounterStyleRule', CSSRule, {
      get name() { return of(this).prelude; },
      set name(v) { setName(this, v); },
    });
    describes('CSSCounterStyleRule', 'system symbols additiveSymbols negative prefix suffix range pad speakAs fallback', true);
    cls('CSSFontPaletteValuesRule', CSSRule, { get name() { return of(this).prelude; } });
    describes('CSSFontPaletteValuesRule', 'fontFamily basePalette overrideColors');
    cls('CSSPositionTryRule', CSSRule, { get name() { return of(this).prelude; } });
    cls('CSSViewTransitionRule', CSSRule, {
      get types() { return freeze(listFilter((descriptor(this, 'types') ?? '').split(/\s+/), (v) => v !== '' && v !== 'none')); },
    });
    describes('CSSViewTransitionRule', 'navigation');
    cls('CSSNamespaceRule', CSSRule, {
      get namespaceURI() { return of(this).href; },
      get prefix() { return of(this).prefix; },
    });
    cls('CSSNestedDeclarations', CSSRule);
    holdsRules(grouping);
    holdsRules(classes.CSSStyleRule);
    for (const name of each(['CSSStyleRule', 'CSSFontFaceRule', 'CSSPageRule', 'CSSKeyframeRule', 'CSSNestedDeclarations', 'CSSMarginRule', 'CSSPositionTryRule'])) hasStyle(classes[name]);

    const keyframe = (text) => {
      const parts = listMap(text.split(','), (p) => p.trim().toLowerCase());
      const fits = listEvery(parts, (p) => p === 'from' || p === 'to' || (/^\+?(\d*\.)?\d+(e[+-]?\d+)?%$/.test(p) && parseFloat(p) <= 100));
      return fits ? listMap(parts, (p) => ({ from: '0%', to: '100%' }[p] ?? `${parseFloat(p)}%`)).join(', ') : null;
    };
    const urlOf = (text) => {
      const quoted = /^(["'])((?:\\.|(?!\1)[^])*)\1/.exec(text);
      if (quoted) return [quoted[2].replace(/\\(.)/g, '$1'), text.slice(quoted[0].length)];
      const plain = /^url\(\s*(?:(["'])((?:\\.|(?!\1)[^])*)\1|([^"')]*?))\s*\)/i.exec(text);
      return plain && [(plain[2] ?? plain[3]).replace(/\\(.)/g, '$1'), text.slice(plain[0].length)];
    };
    const IDENT = '-?(?:[a-z_\\\\]|[^\\x00-\\x7f]|-)(?:[\\w-]|\\\\.|[^\\x00-\\x7f])*';
    const isIdent = (text) => new RegExp(`^${IDENT}$`, 'i').test(text);
    const isLayer = (text) => listEvery(text.split('.'), isIdent);
    // The rule in a block of CSS; `null` if it is not valid.
    const parse = (text, parent, sheet, nested) => {
      if (parent && of(parent).depth >= 100) return null;
      text = text.trim();
      const brace = findCss(text, '{;');
      const hasBlock = text[brace] === '{';
      const raw = text.slice(0, brace < 0 ? undefined : brace).trim();
      const head = raw.startsWith('@') || parent && of(parent).kind === 'keyframes' ? stripComments(raw) : raw;
      const { closed } = splitRules(text);
      const body = hasBlock ? text.slice(brace + 1, closed ? text.lastIndexOf('}') : undefined) : '';
      const at = /^@([a-z-]+)/i.exec(head);
      const source = closed ? text : null;
      const make = (name, s) => new classes[name](heir, { prelude: '', body, nests: nested, source, ...s }, parent, sheet);
      if (parent && of(parent).kind === 'keyframes') {
        const key = hasBlock ? keyframe(head) : null;
        return key === null ? null : make('CSSKeyframeRule', { kind: 'keyframe', prelude: key });
      }
      if (at === null) {
        // Nested if a style rule is anywhere around it.
        const selector = hasBlock ? native.selectorText(head, nested || inScope(parent)) : undefined;
        return selector === undefined ? null : make('CSSStyleRule', { kind: 'style', prelude: selector, nests: true });
      }
      const kind = at[1].toLowerCase().replace(/^-(webkit|moz|o)-(?=keyframes)/, '');
      const prelude = oneSpace(head.slice(at[0].length));
      if (parent && of(parent).kind === 'page') {
        return hasBlock && prelude === '' && /^(?:(?:top|bottom)-(?:left-corner|left|center|right|right-corner)|(?:left|right)-(?:top|middle|bottom))$/.test(kind)
          ? make('CSSMarginRule', { kind: 'margin', prelude: kind }) : null;
      }
      if (hasBlock) {
        switch (kind) {
          case 'media': {
            const rule = make('CSSMediaRule', { kind });
            of(rule).media = mediaList(prelude, () => changed(of(rule)));
            return rule;
          }
          case 'supports': return prelude === '' ? null : make('CSSSupportsRule', { kind, prelude });
          case 'container': return prelude === '' ? null : make('CSSContainerRule', { kind, prelude });
          case 'starting-style': return prelude === '' ? make('CSSStartingStyleRule', { kind }) : null;
          case 'layer': return prelude === '' || isLayer(prelude) ? make('CSSLayerBlockRule', { kind, prelude }) : null;
          case 'scope': {
            const part = (t) => {
              const end = t[0] === '(' ? closing(t) : -1;
              return end < 0 ? undefined : [t.slice(1, end), t.slice(end + 1).trim()];
            };
            let rest = prelude;
            let from = null;
            let to = null;
            if (rest[0] === '(') {
              const found = part(rest);
              if (!found) return null;
              from = native.selectorText(found[0], nested || inScope(parent));
              rest = found[1];
            }
            if (/^to\b/i.test(rest)) {
              const found = part(rest.slice(2).trim());
              if (!found) return null;
              to = native.selectorText(found[0], true);
              rest = found[1];
            }
            if (rest !== '' || from === undefined || to === undefined) return null;
            return make('CSSScopeRule', { kind, from, to, nests: nested });
          }
          case 'keyframes': {
            const name = /^(["'])(.*)\1$/.exec(prelude)?.[2] ?? prelude;
            return name === '' || (name === prelude && !isIdent(name)) ? null : make('CSSKeyframesRule', { kind, prelude: name });
          }
          // The last ones, without an interface here, are kept as they are.
          case 'counter-style': return isIdent(prelude) && prelude.toLowerCase() !== 'none' ? make('CSSCounterStyleRule', { kind, prelude }) : null;
          case 'font-palette-values': return prelude.startsWith('--') && isIdent(prelude) ? make('CSSFontPaletteValuesRule', { kind, prelude }) : null;
          case 'position-try': return prelude.startsWith('--') && isIdent(prelude) ? make('CSSPositionTryRule', { kind, prelude }) : null;
          case 'view-transition': return prelude === '' ? make('CSSViewTransitionRule', { kind }) : null;
          case 'font-feature-values': case 'color-profile':
            return closed ? make('CSSRule', { kind: 'other' }) : null;
          case 'font-face': return prelude === '' ? make('CSSFontFaceRule', { kind }) : null;
          case 'page': {
            const selector = pageSelector(prelude);
            return selector === null ? null : make('CSSPageRule', { kind, prelude: selector, nests: true });
          }
          case 'property': return prelude.startsWith('--') && isIdent(prelude) ? make('CSSPropertyRule', { kind, prelude }) : null;
        }
        return null;
      }
      if (kind === 'layer') {
        const names = listMap(prelude.split(','), (n) => n.trim());
        return listEvery(names, isLayer) ? make('CSSLayerStatementRule', { kind: 'layer-statement', prelude: names.join(', ') }) : null;
      }
      if (kind === 'namespace') {
        const prefix = new RegExp(`^${IDENT}(?=\\s)`, 'i').exec(prelude)?.[0] ?? '';
        const url = urlOf(prelude.slice(prefix.length).trim());
        return url && url[1].trim() === '' ? make('CSSNamespaceRule', { kind, prefix, href: url[0] }) : null;
      }
      if (kind !== 'import') return null;
      const url = urlOf(prelude);
      if (!url) return null;
      let rest = url[1].trim();
      let layer = null;
      let supports = null;
      const named = /^layer(?:\(\s*([^)]*?)\s*\)|(?![\w(-]))/i.exec(rest);
      if (named && (named[1] === undefined || isLayer(named[1]))) {
        layer = named[1] ?? '';
        rest = rest.slice(named[0].length).trim();
      }
      if (/^supports\(/i.test(rest)) {
        const end = closing(rest.slice(8));
        supports = rest.slice(9, 8 + end).trim();
        rest = rest.slice(9 + end).trim();
      }
      const rule = make('CSSImportRule', { kind, href: url[0], layer, supports });
      of(rule).media = mediaList(rest, () => changed(of(rule)));
      return rule;
    };
    // The end of the bracket that the text starts with.
    const closing = (text) => {
      const end = findCss(text.slice(1), ')');
      return end < 0 ? -1 : end + 1;
    };
    const inScope = (rule) => {
      for (let r = rule; r; r = r.parentRule) if (of(r).kind === 'scope' || of(r).kind === 'style') return true;
      return false;
    };

    // Rules of a <style> live in its text, so changes here reach the page.
    class StyleSheet {
      #owner; #media; #seen = ''; #off;
      constructor(key = undefined, owner = undefined, media = undefined, off = undefined) {
        guardHeir(key);
        this.#owner = owner;
        this.#off = off;
        if (owner === null) this.#media = mediaList(media, () => {});
      }
      get type() { return this.#off, 'text/css'; }
      get href() { return this.#owner?.localName === 'link' ? this.#owner.href : null; }
      get ownerNode() { return this.#owner && inDocument(this.#owner) ? this.#owner : null; }
      get parentStyleSheet() { return this.#off, null; }
      get title() { return this.#owner?.title || null; }
      get media() {
        const owner = this.#owner;
        if (owner === null) return this.#media;
        const text = owner.getAttribute('media') ?? '';
        if (this.#media === undefined) {
          this.#media = mediaList(text, () => owner.setAttribute('media', this.#seen = this.#media.mediaText));
        } else if (this.#seen !== text) fillMedia(this.#media, text);
        this.#seen = text;
        return this.#media;
      }
      set media(v) { this.media.mediaText = v; }
      get disabled() { return this.#off; }
      set disabled(v) { this.#off = !!v; }
    }
    tag(StyleSheet);
    classes.StyleSheet = StyleSheet;
    class CSSStyleSheet extends StyleSheet {
      #owner; #text = ''; #rules = null; #seen = null; #stamp = 0;
      constructor(options = undefined) {
        const own = options === only;
        if (!own && options != null && typeof options !== 'object' && typeof options !== 'function') throw new TypeError('the options are not an object');
        const { baseURL, disabled, media } = own ? {} : options ?? {};
        if (baseURL != null && !URL.canParse(baseURL, document.baseURI)) throw new DOMException('the base is not a URL', 'NotAllowedError');
        super(heir, own ? arguments[1] : null, isA('MediaList', media) ? media.mediaText : media, !!disabled);
        this.#owner = own ? arguments[1] : null;
      }
      get ownerRule() { return this.#seen, null; }
      #source() {
        const owner = this.#owner;
        if (owner === null) return this.#text;
        if (owner.localName === 'style') return owner.textContent;
        // The host has the text, and gives it only if it is another one.
        const got = rare(8).linkSheet(owner, this.#stamp);
        if (got === true) return this.#seen;
        this.#stamp = 0;
        if (got === null) throw new DOMException('the sheet is of another origin', 'SecurityError');
        if (got === undefined) return '';
        this.#stamp = got[0];
        return got[1];
      }
      get cssRules() {
        const text = this.#source();
        if (text !== this.#seen) {
          this.#seen = text;
          const rules = listFilter(listMap(splitRules(text), (t) => parse(t, null, this, false)), (rule) => rule !== null && (this.#owner !== null || of(rule).kind !== 'import'));
          // The list stays the same object.
          if (this.#rules === null) this.#rules = asList('CSSRuleList', rules);
          else {
            listEach(this.#rules, detach);
            this.#rules.length = 0;
            listEach(rules, (rule, i) => { this.#rules[i] = rule; });
          }
        }
        return this.#rules;
      }
      get rules() { return this.cssRules; }
      #store(text) {
        if (this.#owner === null) this.#text = text;
        else if (this.#owner.localName === 'style') native.sheetText(this.#owner, text, false);
        else this.#stamp = rare(8).setLinkSheet(this.#owner, text);
        for (const style of each(adopters.get(this) ?? [])) native.sheetText(style, text, false);
        if (sheetIds.has(this)) rare(8).adoptSheets(null, [sheetIds.get(this)], [text]);
      }
      // The rules have changed, and stay the objects they are.
      #rewrite() {
        const text = listMap(this.#rules, internals.ruleText).join('\n');
        this.#store(text);
        if (this.#stamp !== 0) this.#seen = text;
        else if (this.#owner?.localName === 'link') {
          // Next time the rules are those that the page has.
          this.#seen = null;
          throw new DOMException('the sheet cannot be changed', 'InvalidAccessError');
        } else this.#seen = this.#source();
      }
      insertRule(text, index = 0) {
        need(arguments, 1);
        // The host could not load it.
        if (this.#owner === null && /^\s*@import\b/i.test(stripComments(text = `${text}`))) {
          throw new DOMException('a sheet made by script cannot import others', 'SyntaxError');
        }
        const rules = this.cssRules;
        const { 0: at, 1: clean } = insert(rules, text, index, null, this, false);
        if (at === rules.length - 1 && this.#owner?.localName === 'style') {
          // The usual case for CSS-in-JS: grow without rewriting.
          const more = `${this.#seen === '' || this.#seen.endsWith('\n') ? '' : '\n'}${clean}\n`;
          native.sheetText(this.#owner, more, true);
          this.#seen += more;
        } else this.#rewrite();
        return at;
      }
      deleteRule(index) {
        need(arguments, 1);
        remove(this.cssRules, index);
        this.#rewrite();
      }
      addRule(selector = 'undefined', body = 'undefined', index = undefined) {
        this.insertRule(`${selector}{${body}}`, index ?? this.cssRules.length);
        return -1;
      }
      removeRule(index = 0) { this.deleteRule(index); }
      replaceSync(text) {
        need(arguments, 1);
        if (this.#owner) throw new DOMException('the sheet was not made by script', 'NotAllowedError');
        this.#store(`${text}`);
      }
      async replace(text) {
        need(arguments, 1);
        this.replaceSync(text);
        return this;
      }
      static {
        internals.rewriteSheet = (sheet) => sheet.#rewrite();
        internals.filledSheet = (sheet, text) => { sheet.#store(text); return sheet; };
        internals.sheetText = (sheet) => sheet.#text;
        // Whether script made it, or nothing if it is not one.
        internals.isMade = (sheet) => (#owner in sheet ? sheet.#owner === null : undefined);
      }
    }
    tag(CSSStyleSheet);
    classes.CSSStyleSheet = CSSStyleSheet;
    return classes;
  });
  const sheets = new WeakMap();
  // Also in one without a window, whose nodes are not connected to native code.
  // Its sheets have rules to read and to change, and style nothing.
  const inDocument = (element) => element.isConnected || (inert.has(element.ownerDocument) && element.ownerDocument.contains(element));
  const sheetOf = (element) => {
    if (!inDocument(element)) return null;
    let sheet = sheets.get(element);
    if (!sheet) sheets.set(element, (sheet = new (the('CSSStyleSheet'))(only, element)));
    return sheet;
  };
  // Adopted sheets become <style> elements at the end of the head; that is how
  // the engine gets to see them. Sheets of shadow roots stay unused.
  const adopters = new WeakMap();
  let adopted = [];
  const adopt = (list) => {
    if (list.length === adopted.length && listEvery(list, (sheet, i) => sheet === adopted[i].sheet)) return;
    for (const { style } of each(adopted)) style.remove();
    adopted = listMap(list, (sheet) => {
      const style = document.createElement('style');
      native.sheetText(style, internals.sheetText(sheet), false);
      let all = adopters.get(sheet);
      if (!all) adopters.set(sheet, (all = []));
      listPush(all, style);
      document.head?.appendChild(style);
      return { sheet, style };
    });
  };

  // The list of a document or a shadow root, which acts on every change to it.
  const adoptedLists = new WeakMap();
  const sheetIds = new WeakMap();
  let lastSheet = 0;
  const adoptedBy = (owner) => {
    let entry = adoptedLists.get(owner);
    if (entry !== undefined) return entry;
    const list = [];
    const isIndex = (key) => typeof key === 'string' && /^(?:0|[1-9]\d{0,8})$/.test(key);
    const fits = (sheet) => {
      const made = sheet !== null && typeof sheet === 'object' && isA('CSSStyleSheet', sheet) ? internals.isMade(sheet) : undefined;
      if (made === undefined) throw new TypeError('that is no CSSStyleSheet of this window');
      if (!made) throw new DOMException('the sheet was not made by script', 'NotAllowedError');
      return sheet;
    };
    const changed = () => {
      const sheets = listFilter(list, Boolean);
      if (owner === document) return adopt(sheets);
      // Only told if the embedder can do anything with it.
      if (!native.stylesShadows()) return;
      const ids = listMap(sheets, (sheet) => {
        if (!sheetIds.has(sheet)) sheetIds.set(sheet, ++lastSheet);
        return sheetIds.get(sheet);
      });
      rare(8).adoptSheets(owner, ids, listMap(sheets, internals.sheetText));
    };
    const proxy = new Proxy(list, {
      set(target, key, value) {
        if (isIndex(key)) {
          if (key > target.length) return false;
          fits(value);
        } else if (key === 'length') {
          if (value > target.length) throw new RangeError('the list has no holes');
        } else return Reflect.set(target, key, value);
        if (target[key] !== value) {
          target[key] = value;
          changed();
        }
        return true;
      },
      defineProperty(target, key, d) {
        if (!isIndex(key) && key !== 'length') return Reflect.defineProperty(target, key, d);
        if ('get' in d || 'set' in d || d.configurable === false && key !== 'length' || d.enumerable === false && key !== 'length' || d.writable === false) return false;
        if ('value' in d) this.set(target, key, d.value);
        return true;
      },
      deleteProperty(target, key) {
        if (!isIndex(key)) return Reflect.deleteProperty(target, key);
        // Only the last one goes this way.
        if (key < target.length - 1) return false;
        if (key < target.length) {
          target.length--;
          changed();
        }
        return true;
      },
    });
    adoptedLists.set(owner, (entry = {
      proxy,
      replace(sheets) {
        sheets = listMap([...each(sheets)], fits);
        list.length = 0;
        listEach(sheets, (sheet, i) => { list[i] = sheet; });
        changed();
      },
    }));
    return entry;
  };

  // ----- boxes -----

  section('DOMRectReadOnly DOMRect', () => {
    class DOMRectReadOnly {
      constructor(x = 0, y = 0, width = 0, height = 0) {
        const mutable = new.target === DOMRect || new.target !== DOMRectReadOnly && apply(isPrototypeOf, DOMRect.prototype, [this]);
        saveRecord(this, mutable ? 'DOMRect' : 'DOMRectReadOnly', {
          x: +x, y: +y, width: +width, height: +height,
        });
      }
      get left() { const r = recordOf(this, 'DOMRectReadOnly'); return Math.min(r.x, r.x + r.width); }
      get top() { const r = recordOf(this, 'DOMRectReadOnly'); return Math.min(r.y, r.y + r.height); }
      get right() { const r = recordOf(this, 'DOMRectReadOnly'); return Math.max(r.x, r.x + r.width); }
      get bottom() { const r = recordOf(this, 'DOMRectReadOnly'); return Math.max(r.y, r.y + r.height); }
      toJSON() {
        const { x, y, width, height, top, right, bottom, left } = this;
        return { x, y, width, height, top, right, bottom, left };
      }
      static fromRect(r = {}) { return new DOMRectReadOnly(r?.x, r?.y, r?.width, r?.height); }
    }
    class DOMRect extends DOMRectReadOnly {
      static fromRect(v = {}) { return new DOMRect(v?.x, v?.y, v?.width, v?.height); }
    }
    recordFields(DOMRectReadOnly, 'x y width height');
    recordFields(DOMRect, 'x y width height', true);
    tag(DOMRectReadOnly);
    tag(DOMRect);
    return { DOMRectReadOnly, DOMRect };
  });
  let Rect;
  const newRect = (x, y, width, height) => new (Rect ??= the('DOMRect'))(x, y, width, height);
  const boxOf = (element) => {
    const r = native.rect(element);
    return r === undefined ? newRect() : newRect(r[0], r[1], r[2], r[3]);
  };

  section('DOMPointReadOnly DOMPoint', () => {
    class DOMPointReadOnly {
      constructor(x = 0, y = 0, z = 0, w = 1) {
        const mutable = new.target === DOMPoint || new.target !== DOMPointReadOnly && apply(isPrototypeOf, DOMPoint.prototype, [this]);
        saveRecord(this, mutable ? 'DOMPoint' : 'DOMPointReadOnly', {
          x: +x, y: +y, z: +z, w: +w,
        });
      }
      matrixTransform(m) { return the('DOMMatrix').fromMatrix(m).transformPoint(this); }
      toJSON() { return { ...recordOf(this, 'DOMPointReadOnly') }; }
      static fromPoint(p = {}) { return new DOMPointReadOnly(p?.x, p?.y, p?.z, p?.w); }
    }
    class DOMPoint extends DOMPointReadOnly {
      static fromPoint(v = {}) { return new DOMPoint(v?.x, v?.y, v?.z, v?.w); }
    }
    recordFields(DOMPointReadOnly, 'x y z w');
    recordFields(DOMPoint, 'x y z w', true);
    tag(DOMPointReadOnly);
    tag(DOMPoint);
    return { DOMPointReadOnly, DOMPoint };
  });

  // Sixteen numbers in column order, as `matrix3d()` lists them.
  const matrixArrayType = getOwnPropertyDescriptor(getPrototypeOf(CallBytes.prototype), Symbol.toStringTag).get;
  const matrixArrayLength = getOwnPropertyDescriptor(getPrototypeOf(CallBytes.prototype), 'length').get;
  const makeMatrix = () => {
    const identity = [1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1];
    const from2d = ({ 0: a, 1: b, 2: c, 3: d, 4: e, 5: f }) => [a, b, 0, 0, c, d, 0, 0, 0, 0, 1, 0, e, f, 0, 1];
    const times = (p, q) => listMap(identity, (_, i) => {
      const row = i % 4;
      const column = i - row;
      return p[row] * q[column] + p[row + 4] * q[column + 1] + p[row + 8] * q[column + 2] + p[row + 12] * q[column + 3];
    });
    // Around a line through the origin, in degrees.
    const turn = (x, y, z, angle) => {
      const length = Math.hypot(x, y, z);
      if (length === 0) return identity;
      x /= length;
      y /= length;
      z /= length;
      const c = Math.cos(angle * Math.PI / 180);
      const s = Math.sin(angle * Math.PI / 180);
      const t = 1 - c;
      return [
        t * x * x + c, t * x * y + s * z, t * x * z - s * y, 0,
        t * x * y - s * z, t * y * y + c, t * y * z + s * x, 0,
        t * x * z + s * y, t * y * z - s * x, t * z * z + c, 0,
        0, 0, 0, 1,
      ];
    };
    const parse = (text) => {
      let m = identity;
      for (const { 1: name, 2: list } of each(`${text}`.matchAll(/\b([a-z0-9]+)\(([^()]*)\)/gi))) {
        const v = listMap(listFilter(list.split(/[\s,]+/), Boolean), (word) => {
          const n = parseFloat(word);
          // Angles are told in degrees.
          const unit = /(?:grad|rad|turn)$/i.exec(word);
          if (unit !== null) return n * { grad: 0.9, rad: 180 / Math.PI, turn: 360 }[unit[0].toLowerCase()];
          return /^scale/i.test(name) && word.endsWith('%') ? n / 100 : n;
        });
        if (listSome(v, Number.isNaN)) throw new DOMException(`cannot parse '${text}'`, 'SyntaxError');
        const step = new DOMMatrix();
        switch (name.toLowerCase()) {
          case 'matrix': case 'matrix3d': m = times(m, new DOMMatrix(each(v)).toFloat64Array()); break;
          case 'translate': case 'translate3d': m = times(m, step.translate(...each(v)).toFloat64Array()); break;
          case 'translatex': m = times(m, step.translate(v[0]).toFloat64Array()); break;
          case 'translatey': m = times(m, step.translate(0, v[0]).toFloat64Array()); break;
          case 'scale': m = times(m, step.scale(...each(v)).toFloat64Array()); break;
          case 'translatez': m = times(m, step.translate(0, 0, v[0]).toFloat64Array()); break;
          case 'scale3d': m = times(m, step.scale(v[0], v[1], v[2]).toFloat64Array()); break;
          case 'scalex': m = times(m, step.scale(v[0], 1).toFloat64Array()); break;
          case 'scaley': m = times(m, step.scale(1, v[0]).toFloat64Array()); break;
          case 'scalez': m = times(m, step.scale(1, 1, v[0]).toFloat64Array()); break;
          case 'skew': m = times(m, from2d([1, Math.tan((v[1] ?? 0) * Math.PI / 180), Math.tan(v[0] * Math.PI / 180), 1, 0, 0])); break;
          case 'rotatex': m = times(m, turn(1, 0, 0, v[0])); break;
          case 'rotatey': m = times(m, turn(0, 1, 0, v[0])); break;
          case 'rotate3d': m = times(m, turn(v[0], v[1], v[2], v[3])); break;
          case 'perspective': m = times(m, identity.with(11, -1 / Math.max(v[0], 1))); break;
          case 'skewx': m = times(m, step.skewX(v[0]).toFloat64Array()); break;
          case 'skewy': m = times(m, step.skewY(v[0]).toFloat64Array()); break;
          case 'rotate': case 'rotatez': m = times(m, step.rotate(v[0]).toFloat64Array()); break;
          default: throw new DOMException(`cannot parse '${text}'`, 'SyntaxError');
        }
      }
      return m;
    };
    const axis = { a: 0, b: 1, c: 4, d: 5, e: 12, f: 13 };
    const fromArray = (cls, array, type) => {
      if (apply(matrixArrayType, array, []) !== type) throw new InvocationError('Expected ' + type);
      const n = apply(matrixArrayLength, array, []);
      if (n !== 6 && n !== 16) throw new InvocationError('Expected 6 or 16 numbers');
      const values = [];
      for (let i = 0; i < n; i++) listPush(values, array[i]);
      return new cls(each(values));
    };
    const fromMatrix = (cls, m) => {
      if (m == null || m instanceof DOMMatrixReadOnly) return new cls(m);
      if (typeof m !== 'object' && typeof m !== 'function') throw new InvocationError('Expected a matrix');
      const values = listMap(identity, (_, i) => {
        const value = m[`m${(i >> 2) + 1}${i % 4 + 1}`];
        return value === undefined ? undefined : +value;
      });
      for (const key of each(ownKeys(axis))) {
        const entry = m[key];
        if (entry === undefined) continue;
        const i = axis[key], value = +entry;
        if (values[i] === undefined) values[i] = value;
        else if (values[i] !== value && !(Number.isNaN(values[i]) && Number.isNaN(value))) {
          throw new InvocationError('Conflicting matrix entries');
        }
      }
      const result = new cls(each(listMap(values, (v, i) => v ?? identity[i])));
      const dimension = m.is2D;
      if (dimension && !result.is2D) throw new InvocationError('Expected a 2D matrix');
      if (dimension !== undefined && !dimension) force3D(result);
      return result;
    };
    let force3D;
    class DOMMatrixReadOnly {
      #values = identity; #read; #three = false;
      get #m() { this.#read?.(); return this.#values; }
      set #m(values) { this.#values = values; }
      static {
        force3D = (matrix) => { matrix.#three = true; };
        internals.watchMatrix = (matrix, read) => { matrix.#read = read; };
        internals.copyMatrix = (matrix, other) => {
          matrix.#m = other.#m;
          matrix.#three = other.#three;
        };
      }
      constructor(init = undefined) {
        if (typeof init === 'string') this.#m = parse(init);
        else if (init instanceof DOMMatrixReadOnly) internals.copyMatrix(this, init);
        else if (init !== undefined && init !== null) {
          const values = [...each(pageSequence(init))];
          if (values.length !== 6 && values.length !== 16) throw new TypeError('expected 6 or 16 numbers');
          this.#m = values.length === 6 ? from2d(values) : values;
        }
      }
      #of(m, three = this.#three) {
        const r = new DOMMatrix();
        r.#m = m;
        r.#three = three;
        return r;
      }
      static get(matrix, i) {
        if (typeof matrix !== 'object' || matrix === null || !(#m in matrix)) badReceiver();
        return matrix.#m[i];
      }
      static put(matrix, i, v) { matrix.#m = matrix.#m.with(i, +v); }
      static fromMatrix(m = {}) { return fromMatrix(DOMMatrixReadOnly, m); }
      static fromFloat32Array(m) { return fromArray(DOMMatrixReadOnly, m, 'Float32Array'); }
      static fromFloat64Array(m) { return fromArray(DOMMatrixReadOnly, m, 'Float64Array'); }
      get is2D() {
        const m = this.#m;
        return !this.#three && listEvery([2, 3, 6, 7, 8, 9, 11, 14], (i) => m[i] === 0) && m[10] === 1 && m[15] === 1;
      }
      get isIdentity() { return listEvery(this.#m, (v, i) => v === identity[i]); }
      multiply(other) {
        const rhs = DOMMatrix.fromMatrix(other);
        return this.#of(times(this.#m, rhs.#m), this.#three || rhs.#three);
      }
      translate(x = 0, y = 0, z = 0) {
        return this.#of(times(this.#m, identity.with(12, x).with(13, y).with(14, z)));
      }
      scale(x = 1, y = x, z = 1, ox = 0, oy = 0, oz = 0) {
        const m = times(this.translate(ox, oy, oz).#m, identity.with(0, x).with(5, y).with(10, z));
        return this.#of(m).translate(-ox, -oy, -oz);
      }
      scale3d(by = 1, ox = 0, oy = 0, oz = 0) { return this.scale(by, by, by, ox, oy, oz); }
      rotate(x = 0, y, z) {
        // A single one is around the z axis.
        if (y === undefined && z === undefined) return this.#of(times(this.#m, turn(0, 0, 1, x)));
        const m = times(times(this.#m, turn(0, 0, 1, z ?? 0)), turn(0, 1, 0, y ?? 0));
        return this.#of(times(m, turn(1, 0, 0, x)));
      }
      rotateAxisAngle(x = 0, y = 0, z = 0, angle = 0) { return this.#of(times(this.#m, turn(x, y, z, angle))); }
      rotateFromVector(x = 0, y = 0) { return this.rotate(Math.atan2(y, x) * 180 / Math.PI); }
      skewX(x = 0) { return this.#of(times(this.#m, from2d([1, 0, Math.tan(x * Math.PI / 180), 1, 0, 0]))); }
      skewY(y = 0) { return this.#of(times(this.#m, from2d([1, Math.tan(y * Math.PI / 180), 0, 1, 0, 0]))); }
      scaleNonUniform(x = 1, y = 1) { return this.scale(x, y); }
      flipX() { return this.scale(-1, 1); }
      flipY() { return this.scale(1, -1); }
      inverse() {
        // Gauss-Jordan on [m | identity], by columns.
        const m = listMap([0, 1, 2, 3], (c) => [...each(listSlice(this.#m, 4 * c, 4 * c + 4)), ...each(listSlice(identity, 4 * c, 4 * c + 4))]);
        for (let i = 0; i < 4; i++) {
          let best = i;
          for (let k = i + 1; k < 4; k++) if (Math.abs(m[k][i]) > Math.abs(m[best][i])) best = k;
          if (!m[best][i]) return this.#of(listMap(identity, () => NaN));
          [m[i], m[best]] = each([m[best], m[i]]);
          const pivot = m[i][i];
          m[i] = listMap(m[i], (v) => v / pivot);
          for (let k = 0; k < 4; k++) {
            const factor = m[k][i];
            if (k !== i && factor) m[k] = listMap(m[k], (v, j) => v - factor * m[i][j]);
          }
        }
        return this.#of(listFlatMap(m, (c) => listSlice(c, 4)));
      }
      transformPoint({ x = 0, y = 0, z = 0, w = 1 } = {}) {
        const m = this.#m;
        return new (the('DOMPoint'))(...each(listMap([0, 1, 2, 3], (r) => m[r] * x + m[r + 4] * y + m[r + 8] * z + m[r + 12] * w)));
      }
      static preMultiplySelf(other) {
        const lhs = DOMMatrix.fromMatrix(other);
        this.#m = times(lhs.#m, this.#m);
        this.#three ||= lhs.#three;
        return this;
      }
      static setMatrixValue(text) {
        this.#m = parse(text);
        this.#three = false;
        return this;
      }
      toJSON() {
        const out = {};
        for (const name in axis) out[name] = this.#m[axis[name]];
        for (let i = 0; i < 16; i++) out[`m${(i >> 2) + 1}${i % 4 + 1}`] = this.#m[i];
        out.is2D = this.is2D;
        out.isIdentity = this.isIdentity;
        return out;
      }
      toFloat64Array() { return new Float64Array(this.#m); }
      toFloat32Array() { return new Float32Array(this.#m); }
      toString() {
        const m = this.#m;
        return this.is2D ? `matrix(${listMap([0, 1, 4, 5, 12, 13], (i) => m[i]).join(', ')})` : `matrix3d(${m.join(', ')})`;
      }
    }
    const { get, put, preMultiplySelf, setMatrixValue } = DOMMatrixReadOnly;
    delete DOMMatrixReadOnly.get;
    delete DOMMatrixReadOnly.put;
    delete DOMMatrixReadOnly.preMultiplySelf;
    delete DOMMatrixReadOnly.setMatrixValue;
    class DOMMatrix extends DOMMatrixReadOnly {
      #mutable;
      static fromMatrix(m = {}) { return fromMatrix(DOMMatrix, m); }
      static fromFloat32Array(m) { return fromArray(DOMMatrix, m, 'Float32Array'); }
      static fromFloat64Array(m) { return fromArray(DOMMatrix, m, 'Float64Array'); }
      static check(m) {
        if (typeof m !== 'object' || m === null || !(#mutable in m)) badReceiver();
      }
    }
    const { check } = DOMMatrix;
    delete DOMMatrix.check;
    const coordinate = (name, i) => {
      accessor(DOMMatrixReadOnly.prototype, name, function() { return get(this, i); });
      accessor(DOMMatrix.prototype, name, function() { check(this); return get(this, i); },
        function(v) { check(this); put(this, i, v); });
    };
    for (const name of each(['multiply', 'translate', 'scale', 'scale3d', 'rotate', 'rotateAxisAngle', 'rotateFromVector', 'skewX', 'skewY'])) {
      define(DOMMatrix.prototype, {
        [`${name}Self`](...args) {
          check(this);
          internals.copyMatrix(this, this[name](...each(args)));
          return this;
        },
      });
    }
    define(DOMMatrix.prototype, {
      preMultiplySelf(other) { check(this); return apply(preMultiplySelf, this, [other]); },
      setMatrixValue(text) { check(this); return apply(setMatrixValue, this, [text]); },
      invertSelf() {
        check(this);
        listEach(this.inverse().toFloat64Array(), (v, i) => put(this, i, v));
        return this;
      },
    });
    for (const name of each(ownKeys(axis))) coordinate(name, axis[name]);
    for (let i = 0; i < 16; i++) {
      coordinate(`m${(i >> 2) + 1}${i % 4 + 1}`, i);
    }
    tag(DOMMatrixReadOnly);
    tag(DOMMatrix);
    return { DOMMatrix, DOMMatrixReadOnly, WebKitCSSMatrix: DOMMatrix };
  };
  section('DOMMatrix DOMMatrixReadOnly WebKitCSSMatrix', makeMatrix);

  const isViewport = (element) => element === document.documentElement
    || (element === document.body && document.compatMode === 'BackCompat');

  // ----- scrolling -----

  // What native code calls the element: null is the viewport.
  const scrolled = (element) => (isViewport(element) ? null : element);
  const clientBox = (element, field) => {
    const value = native.scrollBox(scrolled(element), field > 3)?.[field];
    return value === undefined ? undefined : Math.round(value);
  };
  const behaviors = ['auto', 'instant', 'smooth'];
  const aligns = ['start', 'center', 'end', 'nearest'];
  // With `args` as of `scrollTo` and `scrollBy`.
  const scroll = (target, relative, args) => {
    if (args.length === 0) return;
    let { 0: x, 1: y } = args;
    let behavior;
    if (args.length === 1) {
      if (typeof x !== 'object' && x !== undefined) throw new TypeError('the options are not an object');
      ({ left: x, top: y, behavior } = x ?? {});
    }
    const now = native.scrollBox(target, true);
    if (now === undefined) return;
    const place = (v, at) => {
      if (v === undefined) return at;
      return (Number.isFinite(v = Number(v)) ? v : 0) + (relative ? at : 0);
    };
    native.scrollTo(target, place(x, now[0]), place(y, now[1]), behaviors.indexOf(`${behavior}`));
  };

  // ----- attributes as objects -----

  let isAttribute = () => false;
  let attributeRoot;
  let detachAttribute;
  let attachAttribute;
  let attributeText;
  let attributeOf;
  let keepAttribute;
  let dropAttribute;
  let attributesOf;
  const putAttribute = (element, attr) => {
    const uri = attr.namespaceURI;
    if (uri === null) element.setAttribute(attr.name, attributeText(attr));
    else element.setAttributeNS(uri, attr.name, attributeText(attr));
  };
  section('Attr NamedNodeMap', () => {
    class Attr {
      #element; #name; #value; #uri; #root;
      constructor(key, element, name, value, uri = null) {
        guard(key);
        this.#element = element;
        this.#name = name;
        this.#value = value;
        this.#uri = uri;
      }
      get name() { return this.#name; }
      get nodeName() { return this.#name; }
      // Without a namespace, a colon is a part of the name.
      #colon() { return this.namespaceURI === null ? -1 : this.#name.indexOf(':'); }
      get localName() { return this.#name.slice(this.#colon() + 1); }
      get prefix() { return this.#colon() < 0 ? null : this.#name.slice(0, this.#colon()); }
      get namespaceURI() { return this.#element ? rare(5).attributeUri(this.#element, this.#name) : this.#uri; }
      get nodeType() { return 2; }
      get specified() { return true; }
      get ownerElement() { return this.#element; }
      get ownerDocument() { return document; }
      get value() { return this.#element?.getAttribute(this.#name) ?? this.#value; }
      set value(v) {
        this.#value = `${v}`;
        if (this.#element) putAttribute(this.#element, this);
      }
      get nodeValue() { return this.value; }
      set nodeValue(v) { this.value = v; }
      get textContent() { return this.value; }
      set textContent(v) { this.value = v; }
      cloneNode() { return new Attr(only, null, this.#name, this.value, this.namespaceURI); }
      // Kept, without the element it was on.
      static {
        isAttribute = (v) => typeof v === 'object' && v !== null && #name in v;
        // Attributes live only in script. Give each one used as a boundary a
        // private, detached, empty tree so native range comparisons, selection
        // and mutation tracking all agree on its identity and length.
        attributeRoot = (attr) => attr.#root ??= apply(createDocumentFragment, document, []);
        detachAttribute = (attr) => {
          attr.#uri = attr.namespaceURI;
          attr.#value = attr.value;
          attr.#element = null;
        };
        attachAttribute = (attr, element) => { attr.#element = element; };
        attributeText = (attr) => attr.#value;
      }
    }
    tag(Attr);
    // The one object of each attribute that was asked for, by its name.
    const nodes = new WeakMap();
    attributeOf = (element, name) => {
      let known = nodes.get(element);
      if (known === undefined) nodes.set(element, known = new Map());
      let attr = known.get(name);
      if (attr === undefined || attr.ownerElement !== element) known.set(name, attr = new Attr(only, element, name, ''));
      return attr;
    };
    keepAttribute = (element, attr) => {
      if (!nodes.has(element)) nodes.set(element, new Map());
      nodes.get(element).set(attr.name, attr);
    };
    dropAttribute = (element, name) => { nodes.get(element)?.delete(name); };
    // Live: React takes the first one away until none is left.
    const owners = new WeakMap();
    const ownerOf = (map) => {
      const element = owners.get(map);
      if (element === undefined) throw new TypeError('Illegal invocation');
      return element;
    };
    class NamedNodeMap {
      constructor(key) { guard(key); }
      get length() { return ownerOf(this).getAttributeNames().length; }
      item(i) {
        const element = ownerOf(this);
        const name = element.getAttributeNames()[i >>> 0];
        return name === undefined ? null : attributeOf(element, name);
      }
      getNamedItem(name) { return ownerOf(this).getAttributeNode(name); }
      getNamedItemNS(ns, name) { need(arguments, 2); return ownerOf(this).getAttributeNodeNS(ns, name); }
      setNamedItem(attr) { return ownerOf(this).setAttributeNode(attr); }
      setNamedItemNS(attr) { return ownerOf(this).setAttributeNode(attr); }
      removeNamedItem(name) {
        need(arguments, 1);
        const attr = this.getNamedItem(name);
        if (attr === null) throw new DOMException(`no attribute '${name}'`, 'NotFoundError');
        return ownerOf(this).removeAttributeNode(attr);
      }
      removeNamedItemNS(ns, name) {
        need(arguments, 2);
        const attr = this.getNamedItemNS(ns, name);
        if (attr === null) throw new DOMException(`no attribute '${name}'`, 'NotFoundError');
        return ownerOf(this).removeAttributeNode(attr);
      }
    }
    const INDEX = /^(?:0|[1-9][0-9]*)$/;
    // What is there under `k` that the prototype does not have.
    const found = (t, k) => {
      if (typeof k !== 'string') return undefined;
      const element = owners.get(t);
      const names = element.getAttributeNames();
      if (INDEX.test(k)) return k < names.length ? attributeOf(element, names[k]) : undefined;
      return !(k in t) && A.includes.call(names, k) ? attributeOf(element, k) : undefined;
    };
    const mapTraps = {
      get(t, k, map) { return found(t, k) ?? Reflect.get(t, k, map); },
      has(t, k) { return found(t, k) !== undefined || Reflect.has(t, k); },
      ownKeys(t) {
        const names = owners.get(t).getAttributeNames();
        const keys = [];
        listEach(names, (_, i) => { keys[i] = `${i}`; });
        listEach(names, (name) => { if (!(name in t) && !INDEX.test(name)) keys[keys.length] = name; });
        for (const k of each(Reflect.ownKeys(t))) keys[keys.length] = k;
        return keys;
      },
      getOwnPropertyDescriptor(t, k) {
        const value = found(t, k);
        if (value === undefined) return Reflect.getOwnPropertyDescriptor(t, k);
        return { value, writable: false, enumerable: INDEX.test(k), configurable: true };
      },
      defineProperty(t, k, d) { return found(t, k) === undefined && !INDEX.test(k) && Reflect.defineProperty(t, k, d); },
      deleteProperty(t, k) { return found(t, k) === undefined && Reflect.deleteProperty(t, k); },
    };
    const maps = new WeakMap();
    attributesOf = (element) => {
      let map = maps.get(element);
      if (map === undefined) {
        const t = new NamedNodeMap(only);
        owners.set(t, element);
        map = new Proxy(t, mapTraps);
        owners.set(map, element);
        maps.set(element, map);
      }
      return map;
    };
    define(NamedNodeMap.prototype, { [Symbol.iterator]: A.values });
    tag(NamedNodeMap);
    return { Attr, NamedNodeMap };
  });

  // ----- data-* -----

  // In a block of its own: the scope around it has as many names as V8 keeps
  // in a small table.
  let datasetOf;
  {
    const UPPER = /[A-Z]/g;
    const dashed = new Map();
    let lastKey, lastName;
    const dataName = (key) => (key === lastKey ? lastName : (lastName = dashName(lastKey = key)));
    const dashName = (key) => {
      let name = dashed.get(key);
      if (name === undefined) {
        // A name that no attribute has, as a small letter after `-` cannot be.
        name = /-[a-z]/.test(key) ? 'data-\0' : 'data-' + key.replace(UPPER, (c) => '-' + c.toLowerCase());
        if (dashed.size < 512) dashed.set(key, name);
      }
      return name;
    };
    class DOMStringMap {
      #element = null;
      static bind(map, element) { map.#element = element; }
      static owner(map) { return map.#element; }
    }
    tag(DOMStringMap);
    expose('DOMStringMap', DOMStringMap);
    const owner = DOMStringMap.owner;
    const datasetTraps = {
      get(t, k) {
        return (typeof k === 'string' ? ownAttr(owner(t), dataName(k)) : null) ?? Reflect.get(t, k);
      },
      has: (t, k) => (typeof k === 'string' && ownAttr(owner(t), dataName(k)) !== null) || Reflect.has(t, k),
      set(t, k, v) {
        if (/-[a-z]/.test(k)) throw new DOMException(`'${k}' is not a valid property name`, 'SyntaxError');
        putAttr(owner(t), dataName(k), v);
        return true;
      },
      deleteProperty(t, k) {
        if (typeof k === 'string') dropAttr(owner(t), dataName(k));
        return true;
      },
      ownKeys: (t) => listMap(listFilter(owner(t).getAttributeNames(), (n) => n.startsWith('data-') && !/[A-Z]/.test(n)), (n) => n.slice(5).replace(/-([a-z])/g, (_, c) => c.toUpperCase())),
      getOwnPropertyDescriptor(t, k) {
        const value = typeof k === 'string' ? ownAttr(owner(t), dataName(k)) : null;
        return value === null ? undefined : { value, writable: true, enumerable: true, configurable: true };
      },
      defineProperty(t, k, d) { return datasetTraps.set(t, k, d.value); },
    };
    // The dataset is a private field of the element, which is quicker to read
    // than a WeakMap. An element that is not extensible does not take one.
    class DatasetField extends function (element) { return element; } {
      #dataset;
      constructor(element, dataset) {
        super(element);
        this.#dataset = dataset;
      }
      static get(element) { return #dataset in element ? element.#dataset : undefined; }
    }
    const datasetField = DatasetField.get;
    const datasets = new WeakMap();
    datasetOf = (element) => {
      let set = datasetField(element) ?? datasets.get(element);
      if (set === undefined) {
        const target = new DOMStringMap();
        DOMStringMap.bind(target, element);
        set = new Proxy(target, datasetTraps);
        try {
          new DatasetField(element, set);
        } catch {
          datasets.set(element, set);
        }
      }
      return set;
    };
  }

  // ----- reflected attributes -----
  // These only define accessors, as `decorate` in prelude_html.js must.

  const accessor = (proto, name, get, set) =>
    defineProperty(proto, name, { __proto__: null, get, set, enumerable: true, configurable: true });
  // Each word is `property` or `property=attribute`.
  const words = (list, f) => {
    for (const word of each(list.split(' '))) {
      const { 0: name, 1: attribute = name.toLowerCase() } = word.split('=');
      f(name, copied(attribute));
    }
  };
  // Attributes that script reads and writes as properties of an element. Each
  // function takes a prototype and a list of names, with the name of the
  // attribute behind `=` if it is not the same in lower case. That is all the
  // table there is: the lists stand in the functions that fill the prototypes,
  // and no element keeps anything. The two methods are the native ones, whatever
  // a page puts in their place.
  let reflect;
  {
    const { exec } = RegExp.prototype;
    const { toLowerCase } = String.prototype;
    const read = ownAttr;
    const write = putAttr;
    const pattern = /^[ \t\n\f\r]*([+-]?\d+)/;
    // The rules for parsing integers; NaN if there is none.
    const integerOf = (text) => {
      const found = text === null ? null : apply(exec, pattern, [text]);
      return found === null ? NaN : +found[1] + 0;
    };
    const realPattern = /^[ \t\n\f\r]*([+-]?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?)/;
    const realOf = (text) => {
      const found = text === null ? null : apply(exec, realPattern, [text]);
      const n = found === null ? NaN : +found[1] + 0;
      return n - n === 0 ? n : NaN;
    };
    const tooSmall = () => { throw new DOMException('the number is too small', 'IndexSizeError'); };
    const MOST = 0x7fffffff;
    reflect = {
      integerOf, realOf,
      string: (proto, list) => words(list, (name, attribute) => accessor(proto, name,
        function get() { return read(this, attribute) ?? ''; },
        function set(v) { write(this, attribute, v); })),
      // Setting null is setting the empty string.
      emptied: (proto, list) => words(list, (name, attribute) => accessor(proto, name,
        function get() { return read(this, attribute) ?? ''; },
        function set(v) { write(this, attribute, v === null ? '' : v); })),
      bool: (proto, list) => words(list, (name, attribute) => accessor(proto, name,
        function get() { return read(this, attribute) !== null; },
        function set(v) { flipAttr(this, attribute, !!v); })),
      signed: (proto, list, fallback = 0) => words(list, (name, attribute) => accessor(proto, name,
        function get() {
          const n = integerOf(read(this, attribute));
          return n >= -MOST - 1 && n <= MOST ? n : fallback;
        },
        function set(v) { write(this, attribute, v | 0); })),
      // -1 without a number; the length of a text.
      length: (proto, list) => words(list, (name, attribute) => accessor(proto, name,
        function get() {
          const n = integerOf(read(this, attribute));
          return n >= 0 && n <= MOST ? n : -1;
        },
        function set(v) {
          v |= 0;
          if (v < 0) tooSmall();
          write(this, attribute, v);
        })),
      // What is outside of the limits is moved into them, or if there is no
      // upper one it counts as nothing.
      number: (proto, list, fallback = 0, low = 0, high) => words(list, (name, attribute) => accessor(proto, name,
        function get() {
          const n = integerOf(read(this, attribute));
          if (high !== undefined) return n >= 0 ? n < low ? low : n > high ? high : n : fallback;
          return n >= low && n <= MOST ? n : fallback;
        },
        function set(v) {
          v >>>= 0;
          write(this, attribute, v > MOST ? fallback : v);
        })),
      // Not 0: that is an error, or if `lenient` the default.
      positive: (proto, list, fallback, lenient) => words(list, (name, attribute) => accessor(proto, name,
        function get() {
          const n = integerOf(read(this, attribute));
          return n > 0 && n <= MOST ? n : fallback;
        },
        function set(v) {
          v >>>= 0;
          if (v === 0 && !lenient) tooSmall();
          write(this, attribute, v === 0 || v > MOST ? fallback : v);
        })),
      url: (proto, list) => words(list, (name, attribute) => accessor(proto, name,
        function get() {
          const v = read(this, attribute);
          return v === null ? '' : native.resolve(v, this) ?? v;
        },
        function set(v) { write(this, attribute, v); })),
      // Null without the attribute; setting null removes it.
      nullable: (proto, list) => words(list, (name, attribute) => accessor(proto, name,
        function get() { return read(this, attribute); },
        function set(v) {
          if (v === null || v === undefined) dropAttr(this, attribute);
          else write(this, attribute, v);
        })),
      // One of the keywords, `missing` without the attribute and `invalid` for
      // all other values. A keyword may have another one behind `=` that it
      // stands for; the empty one is `=other`. If `missing` or `invalid` can be null, null is a value.
      keyword: (proto, list, keywords, missing = '', invalid = missing, nulls = missing === null) => {
        // Made on first use: most of these are never read.
        let known;
        const table = () => {
          known = { __proto__: null };
          words(keywords, (name, attribute) => { known[name] = attribute; });
        };
        words(list, (name, attribute) => accessor(proto, name,
          function get() {
            const v = read(this, attribute);
            if (v === null) return missing;
            if (known === undefined) table();
            // The sign for kelvin is no letter here, but its small one is.
            return apply(indexOf, v, ['\u212a']) < 0 ? known[apply(toLowerCase, v, [])] ?? invalid : invalid;
          },
          function set(v) {
            if (nulls && (v === null || v === undefined)) dropAttr(this, attribute);
            else write(this, attribute, v);
          }));
      },
    };
  }
  // A second kind of token list, over any attribute: `relList`, `part`.
  const tokenProperty = (proto, name, attribute, supported) => {
    const lists = new WeakMap();
    accessor(proto, name, function get() {
      let list = lists.get(this);
      if (list === undefined) {
        const element = this;
        const tokens = () => listFilter((ownAttr(element, attribute) ?? '').split(/\s+/), Boolean);
        const store = (t) => putAttr(element, attribute, [...each(new Set(each(t)))].join(' '));
        list = {
          get length() { return tokens().length; },
          get value() { return ownAttr(element, attribute) ?? ''; },
          set value(v) { putAttr(element, attribute, v); },
          item: (i) => tokens()[i] ?? null,
          contains: (t) => tokens().includes(`${t}`),
          add: (...t) => store([...each(tokens()), ...each(t)]),
          remove: (...t) => store(listFilter(tokens(), (x) => !t.includes(x))),
          toggle(t, force = !this.contains(t)) {
            if (force) this.add(t);
            else this.remove(t);
            return force;
          },
          supports: (t) => supported?.includes(`${t}`.toLowerCase()) ?? false,
          forEach: (f) => listEach(tokens(), f),
          toString: () => ownAttr(element, attribute) ?? '',
          [Symbol.iterator]: () => tokens().values(),
        };
        lists.set(this, list);
      }
      return list;
    }, function set(v) { putAttr(this, attribute, v); });
  };

  // ----- nodes -----

  lazy('CaretPosition', () => {
    class CaretPosition {
      #node; #offset;
      constructor(key, node, offset) {
        guard(key);
        this.#node = node;
        this.#offset = offset;
      }
      get offsetNode() { return this.#node; }
      get offset() { return this.#offset; }
      getClientRect() {
        const range = document.createRange();
        range.setStart(this.#node, this.#offset);
        const r = range.getBoundingClientRect();
        return newRect(r.left, r.top, 0, r.height);
      }
    }
    tag(CaretPosition);
    return CaretPosition;
  });
  const xmlName = /^[:A-Z_a-z\xC0-\xD6\xD8-\xF6\xF8-\u02FF\u0370-\u037D\u037F-\u1FFF\u200C\u200D\u2070-\u218F\u2C00-\u2FEF\u3001-\uD7FF\uF900-\uFDCF\uFDF0-\uFFFD\u{10000}-\u{EFFFF}][-:.\w\xB7\xC0-\xD6\xD8-\xF6\xF8-\u037D\u037F-\u1FFF\u200C\u200D\u203F\u2040\u2070-\u218F\u2C00-\u2FEF\u3001-\uD7FF\uF900-\uFDCF\uFDF0-\uFFFD\u{10000}-\u{EFFFF}]*$/u;
  // The namespace that a prefix stands for at an element; `null` for the
  // default one.
  const namespaceOf = (element, prefix) => {
    if (!element) return null;
    if (prefix === 'xml') return 'http://www.w3.org/XML/1998/namespace';
    if (prefix === 'xmlns') return 'http://www.w3.org/2000/xmlns/';
    for (let e = element; e instanceof Element; e = e.parentElement) {
      if (e.namespaceURI !== null && e.prefix === prefix) return e.namespaceURI;
      const declared = e.getAttribute(prefix === null ? 'xmlns' : `xmlns:${prefix}`);
      if (declared !== null) return declared || null;
    }
    return null;
  };
  // The element whose declarations are in scope at a node.
  const scopeOf = (node) => {
    if (node instanceof Element) return node;
    if (node.nodeType === 9) return node.documentElement;
    return node.nodeType === 10 || node.nodeType === 11 ? null : node.parentElement;
  };
  const { setAttribute } = Element.prototype;
  define(Node.prototype, {
    normalize() { rare(5).normalize(this); },
    isSameNode(other) { need(arguments, 1); return this === other; },
    isEqualNode(other) { need(arguments, 1); return other != null && rare(5).equal(this, other) === true; },
    compareDocumentPosition(other) { need(arguments, 1); return native.position(this, other); },
    get baseURI() { return native.resolve('') ?? href; },
    lookupNamespaceURI(prefix) { need(arguments, 1); return namespaceOf(scopeOf(this), prefix == null || prefix === '' ? null : `${prefix}`); },
    lookupPrefix(uri) {
      need(arguments, 1);
      if (uri == null || uri === '') return null;
      for (let e = scopeOf(this); e; e = e.parentElement) {
        if (e.namespaceURI === uri && e.prefix !== null) return e.prefix;
        for (const name of each(e.getAttributeNames())) {
          if (name.startsWith('xmlns:') && e.getAttribute(name) === uri) return name.slice(6);
        }
      }
      return null;
    },
    isDefaultNamespace(uri) { need(arguments, 1); return namespaceOf(scopeOf(this), null) === (uri === '' ? null : uri ?? null); },
  });
  for (const target of each([Node, Node.prototype])) {
    for (const { 0: name, 1: value } of each([['DISCONNECTED', 1], ['PRECEDING', 2], ['FOLLOWING', 4],
      ['CONTAINS', 8], ['CONTAINED_BY', 16], ['IMPLEMENTATION_SPECIFIC', 32]])) {
      defineProperty(target, `DOCUMENT_POSITION_${name}`, { value, enumerable: true });
    }
  }
  define(CharacterData.prototype, {
    appendData(text) { need(arguments, 1); native.replaceData(this, this.length, 0, text); },
    substringData(at, count) {
      need(arguments, 2);
      if (at >>> 0 > this.length) throw new DOMException('offset is beyond the end of the node', 'IndexSizeError');
      return this.data.substr(at >>> 0, count >>> 0);
    },
    insertData(at, text) { need(arguments, 2); native.replaceData(this, at, 0, text); },
    deleteData(at, count) { need(arguments, 2); native.replaceData(this, at, count, ''); },
    replaceData(at, count, text) { need(arguments, 3); native.replaceData(this, at, count, text); },
  });
  define(Text.prototype, {
    splitText(at) { need(arguments, 1); return rare(5).splitText(this, at); },
    get wholeText() {
      let first = this;
      while (first.previousSibling instanceof Text) first = first.previousSibling;
      let text = '';
      for (let n = first; n instanceof Text; n = n.nextSibling) text += n.data;
      return text;
    },
  });

  // Neither can come out of an HTML parser. Native code gives their objects
  // these prototypes.
  lazy('CDATASection', () => illegal('CDATASection', Text));
  lazy('ProcessingInstruction', () => {
    const cls = illegal('ProcessingInstruction', CharacterData);
    // The attributes are what the data says, in the notation of
    // `<?xml-stylesheet?>`; none if any of it is something else.
    const notInXml = /[^\t\n\r -\uD7FF\uE000-\uFFFD\u{10000}-\u{10FFFF}]/u;
    const pattern = /[ \t\r\n]*([^ \t\r\n=]+)[ \t\r\n]*=[ \t\r\n]*(?:"([^"<]*)"|'([^'<]*)')(?=[ \t\r\n]|$)/y;
    const entities = { __proto__: null, amp: '&', lt: '<', gt: '>', quot: '"', apos: "'" };
    const partsOf = (data) => {
      const parts = new Map();
      const end = data.trimEnd().length;
      let good = true;
      pattern.lastIndex = 0;
      while (good && pattern.lastIndex < end) {
        const { 1: name, 2: double, 3: single } = pattern.exec(data) ?? [];
        good = name !== undefined && xmlName.test(name) && !parts.has(name);
        if (!good) break;
        parts.set(name, (double ?? single).replace(/&(?:#(\d+)|#x([\da-fA-F]+)|(\w+));|&/g, (all, decimal, hex, entity) => {
          const code = decimal ? parseInt(decimal, 10) : hex ? parseInt(hex, 16) : -1;
          const text = code < 0 ? entities[entity] : code <= 0x10ffff ? String.fromCodePoint(code) : undefined;
          good &&= text !== undefined && !notInXml.test(text);
          return text;
        }));
      }
      if (!good) parts.clear();
      return parts;
    };
    const signs = { '&': 'amp', '"': 'quot', '<': 'lt', '>': 'gt' };
    const store = (node, parts) => {
      node.data = listMap([...each(parts)], ({ 0: name, 1: value }) => `${name}="${value.replace(/[&"<>]/g, (c) => `&${signs[c]};`)}"`).join(' ');
    };
    const checkName = (name) => {
      if (!xmlName.test(name)) throw new DOMException('that is no name', 'InvalidCharacterError');
    };
    define(cls.prototype, {
      get target() { return rare(5).instructionTarget(this); },
      get sheet() { return null; },
      hasAttributes() { return partsOf(this.data).size > 0; },
      getAttributeNames() { return [...each(partsOf(this.data).keys())]; },
      getAttribute(name) { need(arguments, 1); return partsOf(this.data).get(`${name}`) ?? null; },
      hasAttribute(name) { need(arguments, 1); return partsOf(this.data).has(`${name}`); },
      setAttribute(name, value) {
        need(arguments, 2);
        checkName(name = `${name}`);
        if (notInXml.test(value = `${value}`)) throw new DOMException('the value has characters that XML does not', 'InvalidCharacterError');
        const parts = partsOf(this.data);
        parts.set(name, value);
        store(this, parts);
      },
      removeAttribute(name) {
        need(arguments, 1);
        const parts = partsOf(this.data);
        if (parts.delete(`${name}`)) store(this, parts);
      },
      toggleAttribute(name, force) {
        need(arguments, 1);
        checkName(name = `${name}`);
        const parts = partsOf(this.data);
        const has = parts.has(name);
        if (force === undefined ? has : !force) {
          if (parts.delete(name)) store(this, parts);
          return false;
        }
        if (!has) {
          parts.set(name, '');
          store(this, parts);
        }
        return true;
      },
    });
    return cls;
  });

  // ----- elements -----

  const places = { beforebegin: 0, afterbegin: 1, beforeend: 2, afterend: 3 };
  const placeOf = (where) => {
    const place = places[`${where}`.toLowerCase()];
    if (place === undefined) throw new DOMException(`'${where}' is not a valid position`, 'SyntaxError');
    return place;
  };
  const insertAt = (element, where, node) => {
    const place = placeOf(where);
    if (place === 1) return element.insertBefore(node, element.firstChild);
    if (place === 2) return element.appendChild(node);
    const parent = element.parentNode;
    if (!parent) return null;
    return parent.insertBefore(node, place === 0 ? element : element.nextSibling);
  };
  const need = (args, n) => {
    if (args.length < n) throw new TypeError(`${n} argument${n > 1 ? 's' : ''} required, but only ${args.length} present`);
  };
  const byNamespace = (root, ns, name) => rare(5).byNamespace(root, `${ns ?? ''}`, `${name}`);
  for (const { prototype } of each([Element, Document, DocumentFragment])) {
    define(prototype, { moveBefore(node, child) { rare(5).moveBefore(this, node, child); } });
  }

  reflect.string(Element.prototype, 'elementTiming');
  const { matches } = Element.prototype;
  define(Element.prototype, {
    get attributes() { the('NamedNodeMap'); return attributesOf(this); },
    getAttributeNode(name) {
      need(arguments, 1);
      the('Attr');
      name = `${name}`;
      if (!this.hasAttribute(name)) return null;
      return attributeOf(this, A.includes.call(this.getAttributeNames(), name) ? name : name.toLowerCase());
    },
    getAttributeNodeNS(ns, name) {
      need(arguments, 2);
      const found = native.attributeNS(this, ns, name, 1);
      the('Attr');
      return found === null ? null : attributeOf(this, found);
    },
    setAttributeNode(attr) {
      if (attr.ownerElement === this) return attr;
      if (attr.ownerElement) throw new DOMException('the attribute is in use', 'InUseAttributeError');
      const old = this.getAttributeNodeNS(attr.namespaceURI, attr.localName);
      if (old) {
        detachAttribute(old);
        dropAttribute(this, old.name);
        native.attributeNS(this, attr.namespaceURI, attr.localName, 2);
      }
      putAttribute(this, attr);
      attachAttribute(attr, this);
      keepAttribute(this, attr);
      return old;
    },
    setAttributeNodeNS(attr) { return this.setAttributeNode(attr); },
    removeAttributeNode(attr) {
      if (attr.ownerElement !== this) throw new DOMException('the element does not have this attribute', 'NotFoundError');
      const { namespaceURI, localName } = attr;
      detachAttribute(attr);
      dropAttribute(this, attr.name);
      native.attributeNS(this, namespaceURI, localName, 2);
      return attr;
    },
    getAttributeNS(ns, name) { need(arguments, 2); return native.attributeNS(this, ns, name, 0); },
    setAttributeNS(ns, name, value) {
      need(arguments, 3);
      // Most have no namespace, and those are watched.
      if ((ns == null || ns === '') && /^(?!xmlns$)[^:A-Z]+$/.test(name)) apply(setAttribute, this, [name, value]);
      else rare(5).setAttributeNS(this, ns ?? null, name, value);
    },
    removeAttributeNS(ns, name) { need(arguments, 2); native.attributeNS(this, ns, name, 2); },
    hasAttributeNS(ns, name) { need(arguments, 2); return native.attributeNS(this, ns, name, 0) !== null; },
    getElementsByTagNameNS(ns, name) {
      need(arguments, 2);
      return byNamespace(this, ns, name);
    },
    webkitMatchesSelector: matches,
    insertAdjacentHTML(where, html) { native.insertMarkup(this, placeOf(where), html); },
    insertAdjacentElement(where, element) { need(arguments, 2); return insertAt(this, where, element); },
    insertAdjacentText(where, text) { need(arguments, 2); insertAt(this, where, document.createTextNode(text)); },
    setHTMLUnsafe(html) { native.setMarkup(this, html, true, 'Element setHTMLUnsafe'); },
    getHTML(options) { return rare(5).getHTML(this, !!options?.serializableShadowRoots, [...each(options?.shadowRoots ?? [])]); },
    getBoundingClientRect() { return boxOf(this); },
    getClientRects() {
      const r = native.rect(this);
      return asList('DOMRectList', r === undefined ? [] : [newRect(...each(r))]);
    },
    get clientWidth() { return clientBox(this, 6) ?? (isViewport(this) ? innerWidth : Math.round(boxOf(this).width)); },
    get clientHeight() { return clientBox(this, 7) ?? (isViewport(this) ? innerHeight : Math.round(boxOf(this).height)); },
    get currentCSSZoom() { return native.zoomOf(this); },
    get clientTop() { return clientBox(this, 5) ?? 0; },
    get clientLeft() { return clientBox(this, 4) ?? 0; },
    get scrollWidth() {
      return clientBox(this, 2) ?? Math.max(Math.round(boxOf(this).width), isViewport(this) ? innerWidth : 0);
    },
    get scrollHeight() {
      return clientBox(this, 3) ?? Math.max(Math.round(boxOf(this).height), isViewport(this) ? innerHeight : 0);
    },
    get scrollTop() { return native.scrollBox(scrolled(this), true)?.[1] ?? 0; },
    set scrollTop(v) { scroll(scrolled(this), false, [undefined, v]); },
    get scrollLeft() { return native.scrollBox(scrolled(this), true)?.[0] ?? 0; },
    set scrollLeft(v) { scroll(scrolled(this), false, [v, undefined]); },
    scroll(...args) { scroll(scrolled(this), false, args); },
    scrollTo(...args) { scroll(scrolled(this), false, args); },
    scrollBy(...args) { scroll(scrolled(this), true, args); },
    scrollIntoView(how) {
      const { block = how === false ? 'end' : 'start', inline = 'nearest', behavior } = Object(how);
      rare(8).scrollIntoView(this, aligns.indexOf(`${block}`), aligns.indexOf(`${inline}`), behaviors.indexOf(`${behavior}`));
    },
    scrollIntoViewIfNeeded() { rare(8).scrollIntoView(this, 3, 3, 0); },
    checkVisibility(options) {
      // What is skipped as it is far away is not laid out for the question.
      if (native.skipped(this) ? options?.contentVisibilityAuto : native.rect(this) === undefined) return false;
      if ((options?.visibilityProperty || options?.checkVisibilityCSS)
        && /^(hidden|collapse)$/.test(native.computed(this, 'visibility'))) return false;
      if (options?.opacityProperty || options?.checkOpacity) {
        for (let e = this; e; e = e.assignedSlot ?? e.parentElement ?? e.getRootNode().host) {
          if (Number(native.computed(e, 'opacity') ?? 1) === 0) return false;
        }
      }
      return true;
    },
    get prefix() { return native.prefix(this); },
    get shadowRoot() { return native.shadowRoot(this, false); },
    attachShadow(init) { return attachShadow(this, init); },
    get assignedSlot() { return native.assignedSlot(this); },
    webkitRequestFullscreen() { whenSettled(fullscreen().enter(this), undefined, () => {}); },
    webkitRequestFullScreen() { whenSettled(fullscreen().enter(this), undefined, () => {}); },
    requestFullscreen(options = undefined) { return fullscreen().enter(this, options); },
    requestPointerLock(options = undefined) { return pointerLock().enter(this, options); },
  });
  reflect.string(Element.prototype, 'slot');
  tokenProperty(Element.prototype, 'part', 'part');
  {
    const proto = Element.prototype;
    const { keyword, nullable } = reflect;
    nullable(proto, 'role ariaLabel=aria-label ariaLevel=aria-level ariaValueNow=aria-valuenow '
      + 'ariaValueMin=aria-valuemin ariaValueMax=aria-valuemax ariaValueText=aria-valuetext '
      + 'ariaDescription=aria-description ariaColCount=aria-colcount '
      + 'ariaColIndex=aria-colindex ariaColSpan=aria-colspan '
      + 'ariaKeyShortcuts=aria-keyshortcuts '
      + 'ariaPlaceholder=aria-placeholder ariaPosInSet=aria-posinset '
      + 'ariaRoleDescription=aria-roledescription ariaRowCount=aria-rowcount '
      + 'ariaRowIndex=aria-rowindex ariaRowSpan=aria-rowspan ariaSetSize=aria-setsize '
      + 'ariaBrailleLabel=aria-braillelabel ariaBrailleRoleDescription=aria-brailleroledescription '
      + 'ariaColIndexText=aria-colindextext ariaRelevant=aria-relevant ariaRowIndexText=aria-rowindextext');
    // The states are those of ARIA 1.3.
    keyword(proto, 'ariaBusy=aria-busy ariaDisabled=aria-disabled ariaHidden=aria-hidden ariaModal=aria-modal '
      + 'ariaMultiLine=aria-multiline ariaMultiSelectable=aria-multiselectable ariaReadOnly=aria-readonly '
      + 'ariaRequired=aria-required', 'true false', null, 'false');
    keyword(proto, 'ariaAtomic=aria-atomic', 'true false', null, 'false');
    keyword(proto, 'ariaExpanded=aria-expanded ariaSelected=aria-selected', 'true false', null);
    keyword(proto, 'ariaChecked=aria-checked ariaPressed=aria-pressed', 'true false mixed', null);
    keyword(proto, 'ariaOrientation=aria-orientation', 'horizontal vertical', null);
    keyword(proto, 'ariaAutoComplete=aria-autocomplete', 'inline list both none', null, 'none');
    keyword(proto, 'ariaCurrent=aria-current', 'page step location date time true false', null, 'true');
    keyword(proto, 'ariaHasPopup=aria-haspopup', 'true false menu dialog listbox tree grid', null, 'false');
    keyword(proto, 'ariaInvalid=aria-invalid', 'true false spelling grammar', null, 'true');
    keyword(proto, 'ariaLive=aria-live', 'polite assertive off', null, 'off');
    keyword(proto, 'ariaSort=aria-sort', 'ascending descending other none', null, 'none');
    // Elements that script has named without an id. They count as long as the
    // attribute is the empty string that this has made it, and while they are
    // in a tree around the element.
    let referred;
    const none = (e, attribute) => {
      const of = referred?.get(e);
      if (of !== undefined) delete of[attribute];
    };
    internals.clearTarget = none;
    const around = (e, other) => {
      const root = other.getRootNode();
      for (let r = e.getRootNode(); r; r = r.host?.getRootNode()) if (r === root) return true;
      return false;
    };
    const named = (e, attribute) => {
      const value = ownAttr(e, attribute);
      if (value === null) return none(e, attribute), null;
      const set = referred?.get(e)?.[attribute];
      if (set !== undefined && value === '') return listFilter(listMap(set, (r) => r.deref()), (x) => x && around(e, x));
      none(e, attribute);
      const root = e.getRootNode();
      return listFilter(listMap(value.split(/[ \t\n\f\r]+/), (id) => (id === '' ? null : root.getElementById?.(id)
        ?? (root.nodeType === 1 ? root.querySelector(`#${CSS.escape(id)}`) : null))), Boolean);
    };
    const refer = (e, attribute, list) => {
      for (const x of each(list)) if (!(x instanceof Element)) throw new TypeError('the value is not an Element');
      putAttr(e, attribute, '');
      let of = (referred ??= new WeakMap()).get(e);
      if (of === undefined) referred.set(e, of = create(null));
      of[attribute] = listMap(list, (x) => new WeakRef(x));
    };
    // For `popoverTargetElement` and `commandForElement` too.
    internals.elementNamed = (e, attribute) => {
      const id = ownAttr(e, attribute);
      if (!id) return named(e, attribute)?.[0] ?? null;
      const root = e.getRootNode();
      if (root.nodeType !== 1) return root.getElementById?.(id) ?? null;
      return root.id === id ? root : root.querySelector('#' + CSS.escape(id));
    };
    internals.nameElement = (e, attribute, to) => {
      if (to === null || to === undefined) { none(e, attribute); dropAttr(e, attribute); }
      else refer(e, attribute, [to]);
    };
    let shown;
    const attribute = 'aria-activedescendant';
    accessor(proto, 'ariaActiveDescendantElement',
      function get() { return named(this, attribute)?.[0] ?? null; },
      function set(v) {
        if (v === null || v === undefined) dropAttr(this, attribute);
        else refer(this, attribute, [v]);
      });
    words('ariaControlsElements=aria-controls ariaDescribedByElements=aria-describedby ariaDetailsElements=aria-details '
      + 'ariaErrorMessageElements=aria-errormessage ariaFlowToElements=aria-flowto ariaLabelledByElements=aria-labelledby '
      + 'ariaOwnsElements=aria-owns ariaActionsElements=aria-actions', (name, attribute) => {
      accessor(proto, name,
        function get() {
          const now = named(this, attribute);
          if (now === null) return null;
          // The same array as long as it has the same elements.
          let of = (shown ??= new WeakMap()).get(this);
          if (of === undefined) shown.set(this, of = create(null));
          const old = of[attribute];
          if (old?.length === now.length && listEvery(now, (x, i) => x === old[i])) return old;
          return of[attribute] = freeze(now);
        },
        function set(v) {
          if (v === null || v === undefined) dropAttr(this, attribute);
          else refer(this, attribute, [...each(v)]);
        });
    });
  }

  // ----- fullscreen -----

  const seenIn = (now, root) => {
    if (now === null || !now.isConnected) return null;
    const seen = native.retarget(now, root);
    return seen.getRootNode() === root ? seen : null;
  };
  const fullscreenIn = (root) => seenIn(rare(8).fullscreen(0), root);
  const fullscreen = () => fullscreen.made ??= (() => {
    // Promises until the host says what has become of it: `[element or null, resolve, reject]`.
    let waiting = [];
    const fire = (type, element) => {
      const target = element !== null && element.isConnected ? element : document;
      dispatch(target, new Event(type, { bubbles: true, composed: true }), true);
      dispatch(target, new Event('webkit' + type, { bubbles: true, composed: true }), true);
    };
    const refuse = (element, reject) => {
      later(() => fire('fullscreenerror', element));
      reject(new TypeError('the element cannot fill the screen'));
    };
    internals.fullscreenChanged = (to) => {
      const old = rare(8).fullscreen(0);
      rare(8).fullscreen(3, to);
      if (old !== to) fire('fullscreenchange', to ?? old);
      const all = waiting;
      waiting = [];
      // Whoever leaves has what was wanted also if there is one below.
      for (const { 0: element, 1: resolve, 2: reject } of each(all)) if (element === to || element === null && old !== to) resolve(); else refuse(element, reject);
    };
    return {
      enter: (element, options) => new Promise((resolve, reject) => {
        const { navigationUI } = options ?? {};
        if (navigationUI !== undefined && !['auto', 'show', 'hide'].includes(`${navigationUI}`)) throw new TypeError(`'${navigationUI}' is not a kind of navigation UI`);
        const possible = element.isConnected && element.ownerDocument === document && element.localName !== 'dialog'
          && /^http:\/\/www\.w3\.org\/(?:1999\/xhtml|2000\/svg|1998\/Math\/MathML)$/.test(element.namespaceURI)
          && listIndexOf(native.topLayer(0), element) < 0 && rare(8).fullscreen(1);
        if (possible && rare(8).fullscreen(0) === element) return resolve();
        if (!possible) return refuse(element, reject);
        // The host may answer at once.
        const one = [element, resolve, reject];
        listPush(waiting, one);
        if (rare(8).fullscreen(2, element)) return undefined;
        waiting = listFilter(waiting, (w) => w !== one);
        return refuse(element, reject);
      }),
      leave: (doc) => new Promise((resolve, reject) => {
        if (doc !== document || rare(8).fullscreen(0) === null) throw new TypeError('no element fills the screen');
        listPush(waiting, [null, resolve, reject]);
        if (!rare(8).fullscreen(2, null)) internals.fullscreenChanged(null);
      }),
    };
  })();

  const focusEvents = (target, names, relatedTarget) => {
    for (const name of each(names)) {
      const bubbles = name.startsWith('focus') && name !== 'focus';
      dispatch(target, new (the('FocusEvent'))(name, { bubbles, composed: true, relatedTarget }), true);
    }
  };
  const onPage = (e) => e.isConnected && e.getRootNode({ composed: true }) === document;
  const canFocus = (e) => focusable(e) && !apply(isOne, e, [':disabled, input[type=hidden i]']) && !isInert(e);
  const focusable = (e) => ownAttr(e, 'tabindex') !== null || e.isContentEditable
    || (/^(input|button|select|textarea)$/.test(e.localName) && !e.disabled)
    || (/^(a|area)$/.test(e.localName) && ownAttr(e, 'href') !== null)
    || /^(iframe|summary)$/.test(e.localName);
  // The element with the focus is known to `events.rs`, as the browser wants to
  // know too. A listener may move it elsewhere in the middle.
  const moveFocus = (to) => {
    const old = native.focused(0);
    if (old === to) return;
    native.focused(0, null);
    if (old !== null) {
      focusEvents(old, ['blur', 'focusout'], to);
      if (native.focused(0) !== null || (to !== null && !onPage(to))) return;
    }
    if (to === null) return;
    native.focused(0, to);
    // Editors look at the selection right after `focus()`.
    if (ownAttr(to, 'contenteditable') !== null) internals.enterHost(to, true);
    focusEvents(to, ['focus', 'focusin'], old);
  };
  const isInert = (e) => {
    let modal;
    const top = native.topLayer(0);
    for (let i = top.length - 2; i >= 0 && modal === undefined; i -= 2) if (top[i + 1] === 1) modal = top[i];
    for (let x = e; x; x = x.assignedSlot ?? x.parentElement ?? x.getRootNode().host) {
      if (x === modal) return ownAttr(x, 'inert') !== null;
      if (ownAttr(x, 'inert') !== null && x instanceof HTMLElement) return true;
    }
    return modal !== undefined;
  };
  const focusMembers = {
    focus() {
      const root = native.shadowRoot(this, true);
      if (root?.delegatesFocus) {
        // Not if the focus is in there already.
        if (!root.activeElement) listFind([...each(root.querySelectorAll('*'))], canFocus)?.focus();
        return;
      }
      if (onPage(this) && canFocus(this)) moveFocus(this);
    },
    blur() { if (native.focused(0) === this) moveFocus(null); },
    get dataset() { return datasetOf(this); },
    get tabIndex() {
      const n = reflect.integerOf(ownAttr(this, 'tabindex'));
      return n >= -0x80000000 && n <= 0x7fffffff ? n : focusable(this) ? 0 : -1;
    },
    set tabIndex(v) { putAttr(this, 'tabindex', v | 0); },
    get nonce() { return native.nonce(this) ?? ''; },
    set nonce(v) { native.nonce(this, `${v}`); },
  };
  const elementNamespace = getOwnPropertyDescriptor(Element.prototype, 'namespaceURI').get;
  const checkElement = (element, space, local) => {
    if (native.nodeKind(element) !== 1 || apply(elementNamespace, element, []) !== space
        || local !== undefined && apply(localNameOf, element, []) !== local) badReceiver();
    return element;
  };
  // A borrowed style getter must use the element's own style cache and host.
  internals.inlineStyle = (element, space) => styleOf(checkElement(element, space));
  const styleFor = (element, space) =>
    (native.kinOf(0, element)?.internals ?? internals).inlineStyle(element, space);
  const inlineStyle = (proto, space) => define(proto, {
    get style() { return styleFor(this, space); },
    set style(v) { styleFor(this, space).cssText = v; },
  });
  const svgSpace = 'http://www.w3.org/2000/svg';
  const mathSpace = 'http://www.w3.org/1998/Math/MathML';
  define(HTMLElement.prototype, focusMembers);
  define(SVGElement.prototype, focusMembers);
  define(SVGElement.prototype, {
    get className() { return svgAttribute(checkElement(this, svgSpace), 'class', 'String'); },
    get ownerSVGElement() { return this.parentElement?.closest('svg') ?? null; },
    get viewportElement() { return this.ownerSVGElement; },
  });
  inlineStyle(SVGElement.prototype, svgSpace);

  reflect.string(HTMLElement.prototype, 'title lang accessKey');
  define(HTMLElement.prototype, {
    get accessKeyLabel() {
      const keys = ownAttr(this, 'accesskey') ?? '';
      for (const key of each(apply(split, keys, [/[\t\n\f\r ]+/]))) {
        if (/^.$/u.test(key)) return 'Control+Option+' + key;
      }
      return '';
    },
  });
  reflect.bool(SVGElement.prototype, 'autofocus');
  reflect.bool(HTMLElement.prototype, 'inert autofocus');
  {
    const { keyword } = reflect;
    const proto = HTMLElement.prototype;
    keyword(proto, 'dir', 'ltr rtl auto');
    keyword(proto, 'enterKeyHint', 'enter done go next previous search send');
    keyword(proto, 'inputMode', 'none text tel url email numeric decimal search');
    keyword(proto, 'autocapitalize', 'off=none none on=sentences sentences words characters', '', 'sentences');
    keyword(proto, 'popover', 'auto manual hint =auto', null, 'manual');
    keyword(proto, 'writingSuggestions', 'true false =true', 'true', 'true');
  }
  // Elements whose `click` runs. A listener that calls it again has no effect.
  const clicking = atWork(() => new Set());
  const runClick = (element, action) => {
    const active = clicking();
    if (active.has(element) || apply(isOne, element, [':disabled'])) return;
    active.add(element);
    try {
      apply(action, element, []);
    } finally {
      active.delete(element);
    }
  };
  const clickOn = function () {
    const type = this.localName === 'input' ? this.type : '';
    const old = readControl(this, 'checked');
    const mixed = type === 'checkbox' && internals.isMixed(this);
    if (mixed) internals.setMixed(this, false);
    if (type === 'checkbox') writeControl(this, 'checked', !old);
    const previous = type === 'radio' ? setChecked(this, true) : null;
    const event = new (the('PointerEvent'))('click', { bubbles: true, cancelable: true, composed: true });
    const kept = dispatch(this, event, false);
    if (type === 'checkbox' || type === 'radio') {
      if (!kept) {
        if (previous && listIndexOf(radioGroup(this), previous) >= 0) setChecked(previous, true);
        else writeControl(this, 'checked', old);
        if (mixed) internals.setMixed(this, true);
      } else if (readControl(this, 'checked') !== old) {
        dispatch(this, new Event('input', { bubbles: true, composed: true }), true);
        dispatch(this, new Event('change', { bubbles: true }), true);
      }
    }
    if (kept) internals.activateButton(this);
    if (kept && /^(?:color|date|datetime-local|file|month|time|week)$/.test(type)) rare(8).activation(2, this);
  };
  define(HTMLElement.prototype, {
    get hidden() {
      const v = ownAttr(this, 'hidden');
      return v !== null && (/^until-found$/i.test(v) ? 'until-found' : true);
    },
    set hidden(v) {
      if (typeof v === 'string' && /^until-found$/i.test(v)) putAttr(this, 'hidden', 'until-found');
      else flipAttr(this, 'hidden', !!v);
    },
    get draggable() {
      const v = ownAttr(this, 'draggable') ?? '';
      if (/^(?:true|false)$/i.test(v)) return v.length === 4;
      const name = apply(localNameOf, this, []);
      return name === 'img' || (name === 'a' && ownAttr(this, 'href') !== null);
    },
    set draggable(v) { putAttr(this, 'draggable', !!v); },
    get spellcheck() { return ownAttr(this, 'spellcheck') !== 'false'; },
    set spellcheck(v) { putAttr(this, 'spellcheck', !!v); },
    get translate() { return ownAttr(this, 'translate') !== 'no'; },
    set translate(v) { putAttr(this, 'translate', v ? 'yes' : 'no'); },
    get contentEditable() { return ownAttr(this, 'contenteditable') ?? 'inherit'; },
    set contentEditable(v) { putAttr(this, 'contenteditable', v); },
    get isContentEditable() { return rare(7).edit(4, this) === true; },
    get innerText() { return renderedText(this); },
    set innerText(text) {
      if (apply(localNameOf, this, []) === 'script') return void rare(8).setScriptText(this, text, 'HTMLScriptElement innerText');
      this.replaceChildren(textLines(text === null ? '' : text, this.ownerDocument));
    },
    get outerText() { return renderedText(this); },
    set outerText(text) { replaceByText(this, text); },
    get offsetWidth() { return native.offsetSize(this, false); },
    get offsetHeight() { return native.offsetSize(this, true); },
    get offsetTop() { return native.offset(this, true); },
    get offsetLeft() { return native.offset(this, false); },
    get offsetParent() { return native.offsetParent(this); },
    click() { runClick(this, clickOn); },
    attachInternals() {
      const definition = definitions.get(this.localName);
      if (!definition || definition.disabled.has('internals') || internalsOf.has(this)) {
        throw new DOMException('the element cannot have internals, or has them already', 'NotSupportedError');
      }
      return new (the('ElementInternals'))(only, this);
    },
  });

  const internalsOf = new WeakMap();
  let hasFormDefinitions = false;
  internals.customFormValue = (e) => internalsOf.has(e) ? internals.formValue(internalsOf.get(e)) : null;
  // Same-origin frames have distinct HTMLElement prototypes. Use the DOM
  // namespace and local name, even when script shadows those properties.
  const isHtmlForm = (e) => native.nodeKind(e) === 1
    && apply(elementNamespace, e, []) === XHTML && apply(localNameOf, e, []) === 'form';
  const formParent = getOwnPropertyDescriptor(Node.prototype, 'parentElement').get;
  const formConnected = getOwnPropertyDescriptor(Node.prototype, 'isConnected').get;
  const formRoot = Node.prototype.getRootNode;
  const documentById = Document.prototype.getElementById;
  const fragmentById = DocumentFragment.prototype.getElementById;
  const formById = (element, id) => {
    if (!id || !apply(formConnected, element, [])) return null;
    const root = apply(formRoot, element, []);
    const candidate = apply(native.nodeKind(root) === 9 ? documentById : fragmentById, root, [id]);
    return isHtmlForm(candidate) ? candidate : null;
  };
  const formOwner = (element) => {
    const id = ownAttr(element, 'form');
    if (id !== null) return formById(element, id);
    let ancestor = apply(closestAncestor, element, ['form']);
    while (ancestor && !isHtmlForm(ancestor)) {
      const parent = apply(formParent, ancestor, []);
      ancestor = parent && apply(closestAncestor, parent, ['form']);
    }
    return ancestor;
  };
  // `validity` of an element: `flags()` is what is wrong now.
  const validities = new WeakMap();
  const validityOf = (element, flags) => {
    let state = validities.get(element);
    if (state === undefined) validities.set(element, state = new (the('ValidityState'))(only, flags));
    return state;
  };
  lazy('ValidityState', () => {
    class ValidityState {
      #flags;
      constructor(key = undefined, flags = undefined) { guard(key); this.#flags = flags; }
      static { internals.validityFlag = (v, name) => !!v.#flags()[name]; }
      get valid() {
        const now = this.#flags();
        return !listSome(FLAGS, (name) => now[name]);
      }
    }
    const FLAGS = 'valueMissing typeMismatch patternMismatch tooLong tooShort rangeUnderflow rangeOverflow stepMismatch badInput customError'.split(' ');
    for (const name of each(FLAGS)) define(ValidityState.prototype, { get [name]() { return internals.validityFlag(this, name); } });
    tag(ValidityState);
    return ValidityState;
  });
  section('ElementInternals', () => {
    const internalsHere = (it) => {
      internals.formValue(it);
      return it;
    };
    class ElementInternals {
      #element; #value = null; #flags = {}; #message = '';
      constructor(key, element) {
        guard(key);
        this.#element = element;
        internalsOf.set(element, this);
      }
      static {
        // What goes into a FormData.
        internals.formValue = (i) => i.#value;
        // For the browser, of those that are in a form.
        internals.formState = (i) => (definitions.get(i.#element.localName)?.formAssociated ? [i.#flags, i.#message, i.#value] : undefined);
      }
      states = new PageSet();
      #inForm() {
        if (definitions.get(this.#element.localName)?.formAssociated) return this.#element;
        throw new DOMException('the element is not form-associated', 'NotSupportedError');
      }
      get shadowRoot() { return native.shadowRoot(this.#element, true); }
      get form() { return formOwner(this.#inForm()); }
      get labels() {
        const { id } = this.#inForm();
        const root = this.#element.getRootNode();
        const byId = id && root.querySelectorAll ? [...each(root.querySelectorAll(`label[for="${CSS.escape(id)}"]`))] : [];
        const around = this.#element.closest('label');
        return native.nodeList(this.#element, around && !byId.includes(around) ? [around, ...each(byId)] : byId);
      }
      get willValidate() { return ownAttr(this.#inForm(), 'disabled') === null; }
      get validity() {
        this.#inForm();
        return validityOf(this.#element, () => this.#flags);
      }
      get validationMessage() { this.#inForm(); return this.#message; }
      setFormValue(value) {
        this.#inForm();
        this.#value = value ?? null;
      }
      setValidity(flags = {}, message = '') {
        this.#inForm();
        const bad = listSome(Object.values(flags), Boolean);
        if (bad && !message) throw new TypeError('a message is required for a flag that is set');
        this.#flags = { ...flags };
        this.#message = bad ? `${message}` : '';
      }
      checkValidity() {
        return internals.examine([this.#inForm()]);
      }
      reportValidity() { return internals.examine([this.#inForm()], true); }
    }
    const said = new WeakMap();
    for (const name of each(ownKeys(Element.prototype))) {
      if (typeof name !== 'string' || name !== 'role' && !/^aria[A-Z]/.test(name)) continue;
      const list = name.endsWith('Elements');
      accessor(ElementInternals.prototype, name, function get() {
        return said.get(internalsHere(this))?.[name] ?? null;
      }, function set(v) {
        let all = said.get(internalsHere(this));
        if (all === undefined) said.set(this, all = create(null));
        all[name] = v === null || v === undefined ? null : list ? freeze([...each(v)]) : name.endsWith('Element') ? v : `${v}`;
      });
    }
    tag(ElementInternals);
    return { ElementInternals };
  });

  define(Text.prototype, { get assignedSlot() { return native.assignedSlot(this); } });
  define(ShadowRoot.prototype, {
    get host() { return rare(5).rootInfo(this)[0]; },
    get mode() { return rare(5).rootInfo(this)[1] ? 'closed' : 'open'; },
    get delegatesFocus() { return rare(5).rootInfo(this)[2]; },
    get slotAssignment() { return rare(5).rootInfo(this)[3] ? 'manual' : 'named'; },
    get clonable() { return rare(5).rootInfo(this)[4]; },
    get serializable() { return rare(5).rootInfo(this)[5]; },
    get innerHTML() { return rare(5).getHTML(this, false, []); },
    set innerHTML(html) { native.setMarkup(this, html, false, 'ShadowRoot innerHTML'); },
    setHTMLUnsafe(html) { native.setMarkup(this, html, true, 'ShadowRoot setHTMLUnsafe'); },
    getHTML(options) { return rare(5).getHTML(this, !!options?.serializableShadowRoots, [...each(options?.shadowRoots ?? [])]); },
    get activeElement() {
      const active = native.focused(0);
      if (active === null) return null;
      const seen = native.retarget(active, this);
      return seen.getRootNode() === this ? seen : null;
    },
    get styleSheets() {
      const all = listFilter(listMap(listFilter([...each(this.querySelectorAll('style, link[rel~="stylesheet" i]'))], (e) => !listSome(adopted, (a) => a.style === e)), sheetOf), Boolean);
      return asList('StyleSheetList', all);
    },
    get adoptedStyleSheets() { return adoptedBy(this).proxy; },
    set adoptedStyleSheets(v) { adoptedBy(this).replace(v); },
    get fullscreenElement() { return fullscreenIn(this); },
    get pointerLockElement() { return seenIn(pointerLock.made?.element() ?? null, this); },
    elementFromPoint(x, y) { return elementsAt(this, x, y, true)[0] ?? null; },
    elementsFromPoint(x, y) { return elementsAt(this, x, y, false); },
    getSelection: () => getSelection(),
  });
  defineHandlers([ShadowRoot.prototype], ['slotchange']);
  let shadowNoted = false;
  const attachShadow = (host, init) => {
    const mode = `${init?.mode}`;
    if (mode !== 'open' && mode !== 'closed') throw new TypeError(`'${mode}' is not a mode of a shadow root`);
    if (definitionOf(host)?.disabled.has('shadow')) {
      throw new DOMException('the element does without a shadow root', 'NotSupportedError');
    }
    const root = rare(5).attachShadow(host, mode === 'closed', !!init.delegatesFocus,
      init.slotAssignment === 'manual', !!init.clonable, !!init.serializable);
    if (!shadowNoted && !native.stylesShadows()) {
      shadowNoted = true;
      native.log(3, 'shadow DOM is not rendered yet');
    }
    return root;
  };
  // Shadow trees are not rendered yet. The children of the host are shown
  // instead, as far as the shadow tree has a visible slot for them. Runs once,
  // when the page is finished, as it changes the light tree.
  const hideUnslotted = () => {
    if (native.stylesShadows()) return;
    // An empty tree means that the component did not get to render.
    for (const host of each(rare(5).shadowHosts())) {
      const visible = new Set();
      for (const slot of each(native.shadowRoot(host, true).querySelectorAll('slot'))) {
        if (!slot.closest('[hidden]')) visible.add(ownAttr(slot, 'name') ?? '');
      }
      for (const child of each([...each(host.childNodes)])) {
        if (child instanceof Element) {
          if (visible.has(ownAttr(child, 'slot') ?? '')) continue;
          native.setStyle(child, `${ownAttr(child, 'style') ?? ''};display:none !important`);
        } else if (child instanceof Text && !visible.has('')) {
          child.data = '';
        }
      }
    }
  };

  // ----- observers -----

  const callbackArg = (callback) => {
    if (typeof callback !== 'function') throw new TypeError("parameter 1 is not of type 'Function'");
    return forLater(callback);
  };
  section('MutationRecord MutationObserver WebKitMutationObserver', () => {
    const mutationObservers = new Map();
    let lastObserver = 0;
    const mutationKinds = ['childList', 'attributes', 'characterData'];
    class MutationRecord {
      // `[kind, target, added, removed, previous, next, name, old]`
      #r;
      constructor(key, r) {
        guard(key);
        r[2] ??= [];
        r[3] ??= [];
        this.#r = r;
      }
      get type() { return mutationKinds[this.#r[0]]; }
      get target() { return this.#r[1]; }
      get addedNodes() { return this.#r[2]; }
      get removedNodes() { return this.#r[3]; }
      get previousSibling() { return this.#r[4]; }
      get nextSibling() { return this.#r[5]; }
      get attributeName() { return this.#r[6]; }
      get attributeNamespace() { return this.#r[8]; }
      get oldValue() { return this.#r[7]; }
    }
    tag(MutationRecord);
    const recordsOf = (id) => listMap(native.records(id), (r) => {
      const record = new MutationRecord(only, r);
      for (const list of each([record.addedNodes, record.removedNodes])) {
        defineProperty(list, 'item', { value: (i) => list[i] ?? null });
      }
      return record;
    });
    class MutationObserver {
      #id = ++lastObserver; #callback;
      constructor(callback) { this.#callback = callbackArg(callback); }
      observe(target, options = {}) {
        if (!(target instanceof Node)) {
          if (observeElsewhere(this, 'MutationObserver', this.#callback, target, options)) return;
          throw new TypeError("parameter 1 is not of type 'Node'");
        }
        const { attributeFilter, attributeOldValue, attributes = attributeFilter !== undefined || attributeOldValue !== undefined,
          characterData: data, characterDataOldValue, childList, subtree } = options ?? {};
        const characterData = data === undefined ? characterDataOldValue !== undefined : data;
        if (!attributes && (attributeOldValue || attributeFilter !== undefined)
            || !characterData && characterDataOldValue) {
          throw new TypeError('the requested mutation type is disabled');
        }
        if (!childList && !attributes && !characterData) {
          throw new TypeError("The options object must set at least one of 'attributes', 'characterData', or 'childList' to true.");
        }
        const bits = (childList ? 1 : 0) | (attributes ? 2 : 0) | (characterData ? 4 : 0)
          | (subtree ? 8 : 0) | (attributeOldValue ? 16 : 0) | (characterDataOldValue ? 32 : 0);
        const filter = attributeFilter === undefined ? undefined : listMap([...each(pageSequence(attributeFilter))], (v) => `${v}`);
        native.observe(this.#id, target, bits, filter);
        mutationObservers.set(this.#id, { observer: this, callback: this.#callback });
      }
      disconnect() {
        native.disconnect(this.#id);
        mutationObservers.delete(this.#id);
        for (const o of each(helpersOf(this))) o.disconnect();
      }
      takeRecords() { return [...each(recordsOf(this.#id)), ...each(listFlatMap(helpersOf(this), (o) => o.takeRecords()))]; }
    }
    tag(MutationObserver);
    internals.deliver = () => {
      for (const id of each(native.waiting())) {
        const entry = mutationObservers.get(id);
        const records = recordsOf(id);
        if (entry === undefined || records.length === 0) continue;
        try {
          apply(entry.callback, entry.observer, [records, entry.observer]);
        } catch (e) {
          native.report(e);
        }
      }
    };
    return { MutationRecord, MutationObserver, WebKitMutationObserver: MutationObserver };
  });

  section('IntersectionObserverEntry IntersectionObserver ResizeObserver', () => {
    // Observers of layout. Native code decides what is new and calls `onLayout`;
    // it also knows which targets there are, so that none is kept from being
    // collected. With a host that knows no layout, each is reported once, in a
    // task of its own.
    const watchers = new Map(); // id -> function that takes entries
    const DOMRectReadOnly = the('DOMRectReadOnly');
    let lastWatcher = 0;
    let sweepWatchers = 64;
    internals.onLayout = (id, list) => watchers.get(id)?.(list);
    const watching = (id, receive) => {
      if (watchers.has(id)) return;
      if (watchers.size >= sweepWatchers) {
        // All targets of some may have been freed.
        for (const old of each(watchers.keys())) if (!rare(8).watches(old)) watchers.delete(old);
        sweepWatchers = Math.max(64, watchers.size * 2);
      }
      watchers.set(id, receive);
    };
    const unwatch = (id, target) => {
      rare(8).unwatch(id, target);
      if (!rare(8).watches(id)) watchers.delete(id);
    };
    const reportOnce = (make, deliver) => {
      const targets = new Set();
      const seen = new WeakSet();
      let waiting = [];
      return {
        add(target) {
          targets.add(target);
          if (seen.has(target)) return;
          seen.add(target);
          if (listPush(waiting, target) === 1) later(deliver);
        },
        remove(target) {
          if (target) targets.delete(target);
          else targets.clear();
        },
        take() {
          const list = listMap(listFilter(waiting, (t) => targets.has(t)), make);
          waiting = [];
          return list;
        },
      };
    };
    const needElement = (target) => {
      if (!isElement(target)) throw new TypeError("parameter 1 is not of type 'Element'");
    };
    const parseMargin = (text) => {
      const sides = listMap(`${text ?? '0px'}`.trim().split(/\s+/), (side) => {
        const m = side === '' ? [0, 0, 'px'] : /^([+-]?(?:\d+\.?\d*|\.\d+))(px|%)$/i.exec(side);
        if (m === null) throw new DOMException('a margin must be given in pixels or percent', 'SyntaxError');
        return [Number(m[1]), m[2].toLowerCase()];
      });
      if (sides.length > 4) throw new DOMException('a margin has at most four sides', 'SyntaxError');
      const { 0: top, 1: right = top, 2: bottom = top, 3: left = right } = sides;
      return [top, right, bottom, left];
    };
    const showMargin = (sides) => listMap(sides, (side) => side.join('')).join(' ');
    class IntersectionObserverEntry {
      constructor(key = undefined, target, time, isIntersecting, ratio, bounds, part, root) {
        guard(key);
        saveRecord(this, 'IntersectionObserverEntry', {
          target, time, isIntersecting, isVisible: false, intersectionRatio: ratio,
          boundingClientRect: bounds, intersectionRect: part, rootBounds: root,
        });
      }
    }
    recordFields(IntersectionObserverEntry,
      'target time isIntersecting isVisible intersectionRatio boundingClientRect intersectionRect rootBounds');
    tag(IntersectionObserverEntry);
    class IntersectionObserver {
      #id = ++lastWatcher; #callback; #root; #margin; #scrollMargin; #thresholds; #records = []; #once = null;
      constructor(callback, options) {
        this.#callback = callbackArg(callback);
        const root = options?.root ?? null;
        if (root !== null && !(root instanceof Element) && root !== document) {
          throw new TypeError("'root' is neither an element nor the document");
        }
        this.#root = root;
        this.#margin = parseMargin(options?.rootMargin);
        this.#scrollMargin = parseMargin(options?.scrollMargin);
        const thresholds = options?.threshold ?? 0;
        const list = typeof thresholds === 'object' ? Array.from(thresholds, Number) : [Number(thresholds)];
        if (!listEvery(list, Number.isFinite)) throw new TypeError('a threshold is not a finite number');
        if (!listEvery(list, (t) => t >= 0 && t <= 1)) throw new RangeError('a threshold must be between 0 and 1');
        this.#thresholds = freeze(list.length ? listSort(list, (a, b) => a - b) : [0]);
      }
      observe(target) {
        needElement(target);
        if (!(target instanceof Element) && observeElsewhere(this, 'IntersectionObserver', this.#callback, target, {
          rootMargin: this.rootMargin, scrollMargin: this.scrollMargin, threshold: this.#thresholds,
        })) return;
        const margins = listFlatMap([...each(this.#margin), ...each(this.#scrollMargin)], ({ 0: value, 1: unit }) => [value, unit === '%' ? 1 : 0]);
        if (rare(8).watchSight(this.#id, target, this.#root, margins, this.#thresholds)) {
          watching(this.#id, (list) => {
            for (const one of each(list)) {
              const { 0: node, 1: time, 2: on, 3: ratio } = one;
              const r = listSlice(one, 4);
              const record = new IntersectionObserverEntry(only, node, time, on !== 0, ratio,
                new DOMRectReadOnly(r[0], r[1], r[2], r[3]), new DOMRectReadOnly(r[4], r[5], r[6], r[7]),
                new DOMRectReadOnly(r[8], r[9], r[10], r[11]));
              if (listPush(this.#records, record) === 1) native.task(() => this.#deliver());
            }
          });
          return;
        }
        this.#once ??= reportOnce((t) => {
          const box = boxOf(t);
          return new IntersectionObserverEntry(only, t, native.now(), true, 1, box, box,
            new DOMRectReadOnly(0, 0, innerWidth, innerHeight));
        }, () => this.#deliver());
        this.#once.add(target);
      }
      #deliver() {
        const records = this.takeRecords();
        if (records.length) apply(this.#callback, this, [records, this]);
      }
      takeRecords() {
        const records = this.#once?.take() ?? this.#records;
        this.#records = [];
        return records;
      }
      unobserve(target) {
        needElement(target);
        if (!(target instanceof Element)) return listEach(helpersOf(this), (o) => o.unobserve(target));
        this.#once?.remove(target);
        unwatch(this.#id, target);
      }
      disconnect() {
        this.#once?.remove();
        this.#records = [];
        for (const o of each(helpersOf(this))) o.disconnect();
        unwatch(this.#id);
      }
      get root() { return this.#root; }
      get rootMargin() { return showMargin(this.#margin); }
      get scrollMargin() { return showMargin(this.#scrollMargin); }
      get thresholds() { return this.#thresholds; }
      get delay() { return 0; }
      get trackVisibility() { return false; }
    }
    tag(IntersectionObserver);
    const resizeEntry = (target, { 0: left, 1: top, 2: width, 3: height }, border, vertical) => {
      const size = (w, h) => freeze([makeRecord('ResizeObserverSize',
        vertical ? { inlineSize: h, blockSize: w } : { inlineSize: w, blockSize: h })]);
      return makeRecord('ResizeObserverEntry', {
        target, contentRect: new DOMRectReadOnly(left, top, width, height),
        borderBoxSize: freeze([makeRecord('ResizeObserverSize', { inlineSize: border[0], blockSize: border[1] })]),
        contentBoxSize: size(width, height),
        devicePixelContentBoxSize: size(Math.round(width * pixelRatio), Math.round(height * pixelRatio)),
      });
    };
    const resizeBoxes = ['content-box', 'border-box', 'device-pixel-content-box'];
    class ResizeObserver {
      #id = ++lastWatcher; #callback; #once = null;
      constructor(callback) { this.#callback = callbackArg(callback); }
      observe(target, options) {
        needElement(target);
        if (!(target instanceof Element) && observeElsewhere(this, 'ResizeObserver', this.#callback, target, options)) return;
        const box = resizeBoxes.indexOf(`${options?.box ?? 'content-box'}`);
        if (box < 0) throw new TypeError(`'${options.box}' is not a box`);
        if (rare(8).watchSize(this.#id, target, box)) {
          watching(this.#id, (list) => this.#deliver(listMap(list, ({ 0: node, 1: x, 2: y, 3: w, 4: h, 5: inline, 6: block, 7: vertical }) =>
            resizeEntry(node, [x, y, w, h], [inline, block], vertical !== 0))));
          return;
        }
        this.#once ??= reportOnce((t) => {
          const { width, height } = boxOf(t);
          return resizeEntry(t, [0, 0, width, height], [width, height], false);
        }, () => this.#deliver(this.#once.take()));
        this.#once.add(target);
      }
      #deliver(entries) {
        if (entries.length) apply(this.#callback, this, [entries, this]);
      }
      unobserve(target) {
        needElement(target);
        if (!(target instanceof Element)) return listEach(helpersOf(this), (o) => o.unobserve(target));
        this.#once?.remove(target);
        unwatch(this.#id, target);
      }
      disconnect() {
        this.#once?.remove();
        unwatch(this.#id);
        for (const o of each(helpersOf(this))) o.disconnect();
      }
    }
    tag(ResizeObserver);
    return { IntersectionObserverEntry, IntersectionObserver, ResizeObserver };
  });
  section('PerformanceObserver', () => {
    let entryTypes;
    const supported = () => entryTypes ??= freeze(native.reportsPerformance()
      ? ['largest-contentful-paint', 'mark', 'measure', 'navigation', 'paint', 'resource'] : ['mark', 'measure']);
    class PerformanceObserver {
      #callback; #types = new Set(); #records = [];
      constructor(callback) { this.#callback = callbackArg(callback); }
      static #observers = new Set();
      static #seen(entry) {
        for (const o of each(PerformanceObserver.#observers)) o.#take(entry);
      }
      #take(entry) {
        if (this.#types.has(entry.entryType) && listPush(this.#records, entry) === 1) later(() => this.#deliver());
      }
      #deliver() {
        const records = listSort(this.takeRecords(), (a, b) => a.startTime - b.startTime);
        if (records.length === 0) return;
        const list = makeRecord('PerformanceObserverEntryList', { entries: records });
        apply(this.#callback, this, [list, this]);
      }
      observe(options) {
        const types = options?.entryTypes ?? (options?.type === undefined ? null : [options.type]);
        if (types === null) throw new TypeError('either `entryTypes` or `type` is needed');
        if (options.entryTypes) this.#types.clear();
        for (const type of each(types)) {
          if (!PerformanceObserver.supportedEntryTypes.includes(type)) continue;
          this.#types.add(type);
          if (options.buffered) for (const entry of each(the('performance').getEntriesByType(type))) this.#take(entry);
        }
        internals.measured = PerformanceObserver.#seen;
        if (this.#types.size) PerformanceObserver.#observers.add(this);
      }
      disconnect() {
        PerformanceObserver.#observers.delete(this);
        this.#types.clear();
        this.#records = [];
      }
      takeRecords() { return listSplice(this.#records, 0); }
      static get supportedEntryTypes() { return supported(); }
    }
    tag(PerformanceObserver);
    return { PerformanceObserver };
  });

  // ----- custom elements -----

  const definitions = new Map();
  const byConstructor = new Map();
  const upgraded = new WeakMap(); // element -> definition, or null if it failed
  // Elements that left for a document without a window before their upgrade
  // from the page's own had run; it is still due.
  const owed = new WeakSet();
  const constructing = atWork(() => []); // { definition, element } of elements being upgraded; no element once its class has it
  const defined = new Map(); // whenDefined promises
  const nativeCreate = Document.prototype.createElement;
  // `on`: whether there are definitions that extend an element of HTML.
  const extended = { on: false, createNS: Document.prototype.createElementNS };
  // The definition for an element, or undefined.
  const definitionOf = (element) => {
    const { localName } = element;
    const own = definitions.get(localName);
    if (own !== undefined && own.localName === localName) return own;
    if (!extended.on) return undefined;
    const now = upgraded.get(element);
    if (now) return now;
    const name = rare(8).isOf(element);
    const definition = name === null ? undefined : definitions.get(name);
    return definition?.localName === localName ? definition : undefined;
  };

  const attributeChanged = (element, definition, name, old, value, space) => {
    if (definition.observed.has(name) && definition.attributeChanged) {
      apply(definition.attributeChanged, element, [name, old, value, space]);
    }
  };
  const guarded = (f) => {
    try {
      f();
    } catch (e) {
      native.report(e);
    }
  };
  // `fresh`: this stands for a construction that the parser or createElementNS
  // owed, during which `new` of the class makes another element.
  const upgrade = (element, definition, fresh = false) => {
    upgraded.set(element, null);
    setPrototypeOf(element, definition.prototype);
    listPush(constructing(), { definition, element, fresh });
    try {
      // In a construction that is only stood for, this is not an error of the page.
      // Elements that extend one of HTML are upgraded there too, where it is one.
      if (new definition.constructor() !== element) {
        if (fresh && definition.localName === definition.name) return;
        throw new TypeError('the constructor returned another element');
      }
    } catch (e) {
      native.report(e);
      return;
    } finally {
      listPop(constructing());
    }
    upgraded.set(element, definition);
    for (const name of each(element.getAttributeNames())) {
      const value = ownAttr(element, name);
      const attr = value === null ? element.getAttributeNode(name) : null;
      if (attr === null) guarded(() => attributeChanged(element, definition, name, null, value, null));
      else guarded(() => attributeChanged(element, definition, attr.localName, null, attr.value, attr.namespaceURI));
    }
  };
  // Called by native code: 0 connected, 1 disconnected, 2 attribute, 3 made as
  // a copy, 4 moved by `moveBefore`, 5 came from another document.
  const reactions = (element, kind, name, old, space) => {
    if (kind === 2 && space === null && (name === 'popovertarget' || name === 'commandfor')) {
      internals.clearTarget?.(element, name);
    }
    if (kind === 2 && space === null && apply(localNameOf, element, []) === 'input') {
      inputAttributeChanged(element, name);
    }
    if (kind === 2 && space === null && name === 'open' && apply(localNameOf, element, []) === 'details') {
      internals.detailsChanged(element, old !== null);
    }
    const definition = definitionOf(element);
    if (definition === undefined) {
      if (kind === 2 && space === null && element.localName === 'canvas') canvasParts?.resized(element);
      return;
    }
    let state = upgraded.get(element);
    if (kind === 5) {
      // Here `name` and `old` are the documents.
      if (state === undefined && name === document && owed.has(element)) upgrade(element, definition);
      if (state?.adopted) apply(state.adopted, element, [name, old]);
      return;
    }
    if (state === undefined) {
      if (kind === 1 || kind === 2) return;
      if (inert.has(element.ownerDocument)) {
        if (kind === 0) owed.add(element);
        return;
      }
      upgrade(element, definition, kind === 0 && element.ownerDocument === document && document.readyState === 'loading');
      state = upgraded.get(element);
      if (kind === 0 && !element.isConnected) return;
    }
    if (!state) return;
    if (kind === 2) {
      attributeChanged(element, state, name, old, native.attributeNS(element, space, name, 0), space);
      if (space === null && name === 'form' && state.formAssociated) followForm(element, state);
      if (space === null && name === 'disabled' && state.formAssociated && (old === null) === (ownAttr(element, name) !== null)) {
        apply(state.formDisabled ?? Object, element, [old === null]);
      }
      return;
    }
    if (kind === 3) return;
    if (kind === 4) {
      // Moved: one callback, or both of the others.
      if (state.connectedMove) apply(state.connectedMove, element, []);
      else {
        guarded(() => apply(state.disconnected ?? Object, element, []));
        if (element.isConnected) apply(state.connected ?? Object, element, []);
      }
      return;
    }
    apply((kind === 0 ? state.connected : state.disconnected) ?? Object, element, []);
    if (state.formAssociated) guarded(() => followForm(element, state));
  };
  // Tells an element of a new form owner.
  const owners = new WeakMap();
  const followForm = (element, { formAssociated }) => {
    const form = formOwner(element);
    if (form === (owners.get(element) ?? null)) return;
    owners.set(element, form);
    apply(formAssociated, element, [form]);
  };
  // `new.target` of an HTMLElement constructor call -> the element.
  const { createTextNode, createComment, createDocumentFragment } = Document.prototype;
  const copyNode = Node.prototype.cloneNode;
  // `kind`: 1 for a text, 2 a comment, 3 a fragment, 4 a document, 0 an
  // element, for which `newTarget` has to be known and `data` is the prototype
  // of the interface that was called, if it is not HTMLElement.
  const construct = (newTarget, kind = 0, data = undefined) => {
    if (kind === 5) {
      // A copy of the document `data`; `newTarget` is whether with all in it.
      const copy = dressInert(native.documentOf(newTarget ? data.doctype : null, native.contentType(data)), getPrototypeOf(data));
      if (newTarget) for (const child of each([...each(data.childNodes)])) if (child.nodeType !== 10) copy.appendChild(apply(copyNode, child, [true]));
      return copy;
    }
    if (kind > 0) {
      const node = kind === 1 ? apply(createTextNode, document, [data === undefined ? '' : `${data}`])
        : kind === 2 ? apply(createComment, document, [data === undefined ? '' : `${data}`])
          : kind === 3 ? apply(createDocumentFragment, document, [])
            : dressInert(native.documentOf(null, 'application/xml'), Document.prototype);
      const { prototype } = newTarget;
      if (typeof prototype === 'object' && prototype !== null && prototype !== getPrototypeOf(node)) setPrototypeOf(node, prototype);
      return node;
    }
    const definition = byConstructor.get(newTarget);
    if (definition === undefined || newTarget === HTMLElement) throw new TypeError('Illegal constructor');
    const extending = definition.localName !== definition.name;
    // Of elements without an interface of their own, it is HTMLElement.
    if ((definition.base ?? HTMLElement.prototype) !== (data ?? HTMLElement.prototype)) throw new TypeError('Illegal constructor');
    const all = constructing();
    for (let i = all.length - 1; i >= 0; i--) {
      const waiting = all[i];
      if (waiting.definition !== definition) continue;
      const { element } = waiting;
      if (element === null) {
        if (waiting.fresh) break;
        throw new TypeError('the element is constructed already');
      }
      waiting.element = null;
      return element;
    }
    const element = apply(nativeCreate, document, [definition.localName]);
    const { prototype } = newTarget;
    if (typeof prototype === 'object' && prototype !== null) setPrototypeOf(element, prototype);
    if (extending) rare(8).nameIs(element, definition.name);
    upgraded.set(element, definition);
    return element;
  };
  // Upgrades what is in and below a node, or only the elements with one name.
  const upgradeTree = (root, name) => {
    if (definitions.size === 0) return;
    for (const element of each(native.customElements(root, name))) {
      const definition = definitionOf(element);
      if (definition && !upgraded.has(element)) {
        upgrade(element, definition);
        if (element.isConnected && upgraded.get(element)) guarded(() => reactions(element, 0));
      }
    }
  };
  section('CustomElementRegistry', () => {
    const validName = /^(?!(?:annotation-xml|color-profile|font-face(?:-(?:src|uri|format|name))?|missing-glyph)$)[a-z][^A-Z\0\t\n\f\r />]*-[^A-Z\0\t\n\f\r />]*$/;
    class CustomElementRegistry {
      constructor(key) { guard(key); }
      define(name, constructor, options) {
        name = `${name}`;
        if (typeof constructor !== 'function') throw new TypeError("parameter 2 is not of type 'Function'");
        if (!validName.test(name)) {
          throw new DOMException(`"${name}" is not a valid custom element name`, 'SyntaxError');
        }
        if (definitions.has(name) || byConstructor.has(constructor)) {
          throw new DOMException(`the name "${name}" has already been used with this registry`, 'NotSupportedError');
        }
        let localName = name;
        // The prototype of the elements it extends.
        let base = null;
        const extending = options?.extends;
        if (extending !== undefined) {
          localName = `${extending}`;
          if (validName.test(localName) || (base = getPrototypeOf(apply(nativeCreate, document, [localName]))) === window.HTMLUnknownElement.prototype) {
            throw new DOMException(`"${localName}" is not an element that can be extended`, 'NotSupportedError');
          }
        }
        const { prototype } = constructor;
        if (prototype === null || typeof prototype !== 'object' && typeof prototype !== 'function') throw new TypeError('the constructor has no prototype');
        const callback = (key) => {
          const f = prototype[`${key}Callback`];
          if (f !== undefined && typeof f !== 'function') throw new TypeError(`${key}Callback is not a function`);
          return f && forLater(f);
        };
        const definition = {
          name, localName, base, constructor, prototype,
          connected: callback('connected'),
          disconnected: callback('disconnected'),
          connectedMove: callback('connectedMove'),
          adopted: callback('adopted'),
          attributeChanged: callback('attributeChanged'),
          observed: new Set(),
          disabled: new Set(each(listMap([...each(constructor.disabledFeatures ?? [])], String))),
          formAssociated: localName === name && constructor.formAssociated ? Object : undefined,
        };
        if (definition.attributeChanged) {
          definition.observed = new Set(each(listMap([...each(constructor.observedAttributes ?? [])], String)));
        }
        if (definition.formAssociated) {
          definition.formAssociated = callback('formAssociated') ?? Object;
          definition.formDisabled = callback('formDisabled');
          definition.formReset = callback('formReset');
          hasFormDefinitions = true;
        }
        if (definitions.has(name)) throw new DOMException(`"${name}" was defined meanwhile`, 'NotSupportedError');
        if (definitions.size === 0) {
          // An element that is there already, with what its class says.
          const made = (element, definition) => {
            if (definition !== undefined) upgrade(element, definition, true);
            return element;
          };
          const isOf = (options) => {
            const is = typeof options === 'object' && options !== null ? options.is : undefined;
            return is === undefined ? null : `${is}`;
          };
          const named = (element, is) => {
            if (is === null) return element;
            rare(8).nameIs(element, is);
            return made(element, definitionOf(element));
          };
          // What its class makes for a name, if that is an element as it should
          // be.
          const build = (definition) => {
            try {
              const element = new definition.constructor();
              if (!isElement(element) || element.namespaceURI !== XHTML) throw new TypeError('the constructor made no element of HTML');
              if (element.hasAttributes() || element.firstChild !== null || element.parentNode !== null
                || element.ownerDocument !== document || element.localName !== definition.localName) {
                throw new DOMException('the constructor made something else than a new element', 'NotSupportedError');
              }
              return element;
            } catch (e) {
              native.report(e);
            }
          };
          const failed = (element) => {
            upgraded.set(element, null);
            return setPrototypeOf(element, window.HTMLUnknownElement.prototype);
          };
          define(Document.prototype, {
            createElement(tagName, options = undefined) {
              if (arguments.length === 0) need(arguments, 1);
              tagName = `${tagName}`;
              const is = isOf(options);
              const definition = definitions.get(tagName) ?? definitions.get(tagName.toLowerCase());
              if (definition === undefined || definition.localName !== definition.name || is !== null || inert.has(this)) {
                return named(apply(nativeCreate, this, [tagName]), is);
              }
              return build(definition) ?? failed(apply(nativeCreate, this, [tagName]));
            },
            createElementNS(ns, name, options = undefined) {
              if (arguments.length < 2) need(arguments, 2);
              const element = apply(extended.createNS, this, [ns, name]);
              if (element.namespaceURI !== XHTML || inert.has(this)) return element;
              const is = isOf(options);
              return is === null ? made(element, definitionOf(element)) : named(element, is);
            },
          });
        }
        definitions.set(name, definition);
        byConstructor.set(constructor, definition);
        native.defineElement(name);
        if (localName !== name) {
          extended.on = true;
          native.defineElement(localName);
        }
        upgradeTree(document, localName);
        defined.get(name)?.resolve(constructor);
      }
      get(name) { return definitions.get(name)?.constructor; }
      getName(constructor) { return byConstructor.get(constructor)?.name ?? null; }
      upgrade(root) { upgradeTree(root); }
      whenDefined(name) {
        const definition = definitions.get(name);
        if (definition) return Promise.resolve(definition.constructor);
        if (!validName.test(name)) {
          return Promise.reject(new DOMException(`"${name}" is not a valid custom element name`, 'SyntaxError'));
        }
        let d = defined.get(name);
        if (d === undefined) defined.set(name, (d = Promise.withResolvers()));
        return d.promise;
      }
    }
    tag(CustomElementRegistry);
    return { CustomElementRegistry };
  });
  lazy('customElements', () => new (the('CustomElementRegistry'))(only), true);
  // There is one for a window. Documents without a window have none.
  define(Document.prototype, { get customElementRegistry() { return this === document ? the('customElements') : null; } });
  for (const { prototype } of each([Element, ShadowRoot])) {
    define(prototype, { get customElementRegistry() { return this.ownerDocument === document ? the('customElements') : null; } });
  }

  // ----- walking the tree -----

  section('NodeFilter TreeWalker NodeIterator', () => {
    const NodeFilter = {
      FILTER_ACCEPT: 1, FILTER_REJECT: 2, FILTER_SKIP: 3, SHOW_ALL: 0xffffffff, SHOW_ELEMENT: 1,
      SHOW_ATTRIBUTE: 2, SHOW_TEXT: 4, SHOW_CDATA_SECTION: 8, SHOW_ENTITY_REFERENCE: 16, SHOW_ENTITY: 32, SHOW_PROCESSING_INSTRUCTION: 64,
      SHOW_COMMENT: 128, SHOW_DOCUMENT: 256, SHOW_DOCUMENT_TYPE: 512, SHOW_DOCUMENT_FRAGMENT: 1024, SHOW_NOTATION: 2048,
    };
    for (const name in NodeFilter) defineProperty(NodeFilter, name, { writable: false, configurable: false });
    // What native code asks about each node, or `undefined`.
    const asker = (filter) => {
      if (filter == null) return undefined;
      if (typeof filter !== 'function' && typeof filter !== 'object') throw new TypeError('the filter is not an object');
      let active = 0;
      return forLater((node) => {
        if (active === run()) throw new DOMException('the filter is running', 'InvalidStateError');
        active = run();
        try {
          return Number(typeof filter === 'function' ? filter(node) : filter.acceptNode(node)) & 65535;
        } finally {
          active = 0;
        }
      }, filter);
    };
    class TreeWalker {
      #root; #show; #filter; #ask; #current;
      constructor(key, root, whatToShow, filter) {
        guard(key);
        if (!isNode(root)) throw new TypeError('the root is not a node');
        this.#root = root;
        this.#show = whatToShow >>> 0;
        this.#ask = asker(filter);
        this.#filter = filter ?? null;
        this.#current = root;
      }
      get root() { return this.#root; }
      get whatToShow() { return this.#show; }
      get filter() { return this.#filter; }
      get currentNode() { return this.#current; }
      set currentNode(node) {
        if (!isNode(node)) throw new TypeError('the current node has to be a node');
        this.#current = node;
      }
      #go(where) {
        // What is neither accepted, rejected nor skipped has no children to
        // look at for the first and the last child.
        const ask = this.#ask && (where === 1 || where === 2) ? (node) => this.#ask(node) || 2 : this.#ask;
        const found = rare(5).walk(this.#root, this.#show, this.#current, where, ask);
        if (found) this.#current = found;
        return found;
      }
      parentNode() { return this.#go(0); }
      firstChild() { return this.#go(1); }
      lastChild() { return this.#go(2); }
      nextSibling() { return this.#go(3); }
      previousSibling() { return this.#go(4); }
      nextNode() { return this.#go(5); }
      previousNode() { return this.#go(6); }
    }
    tag(TreeWalker);
    class NodeIterator {
      #id; #root; #show; #filter; #ask;
      constructor(key, root, whatToShow, filter) {
        guard(key);
        if (!isNode(root)) throw new TypeError('the root is not a node');
        this.#root = root;
        this.#show = whatToShow >>> 0;
        this.#ask = asker(filter);
        this.#filter = filter ?? null;
        this.#id = rare(5).iterator(this, root, this.#show);
      }
      get root() { return this.#root; }
      get whatToShow() { return this.#show; }
      get filter() { return this.#filter; }
      get referenceNode() { return rare(5).iteratorAt(this.#id, false); }
      get pointerBeforeReferenceNode() { return rare(5).iteratorAt(this.#id, true); }
      nextNode() { return rare(5).iterate(this.#id, true, this.#ask); }
      previousNode() { return rare(5).iterate(this.#id, false, this.#ask); }
      detach() {}
    }
    tag(NodeIterator);
    return { NodeFilter, TreeWalker, NodeIterator };
  });

  // ----- ranges and selections -----

  // The points of a range are kept by native code, which moves them along when
  // the tree changes; see `ranges.rs`.
  section('AbstractRange NodeRange StaticRange Range Selection', () => {
    let keep;
    let liveAttribute;
    let point;
    class AbstractRange {
      // The number of a live range, or the points.
      #at;
      constructor(key = undefined) { guardHeir(key); }
      get startOffset() { return point(this, 1); }
      get endOffset() { return point(this, 3); }
      get collapsed() { return point(this, 5); }
      static {
        keep = (range, at) => { range.#at = at; };
        internals.rangeAt = (range) => (typeof range === 'object' && range !== null && #at in range ? range.#at : undefined);
        point = (range, i) => {
          const at = range.#at;
          if (typeof at === 'number') {
            if (i === 0 || i === 2) return liveAttribute(range) ?? rare(7).rangeGet(at, i);
            return rare(7).rangeGet(at, i);
          }
          return i === 5 ? at[0] === at[2] && at[1] === at[3] : at[i];
        };
      }
    }
    tag(AbstractRange);
    class NodeRange extends AbstractRange {
      constructor(key = undefined) { guardHeir(key); super(heir); }
      get startContainer() { return point(this, 0); }
      get endContainer() { return point(this, 2); }
    }
    tag(NodeRange);
    class StaticRange extends NodeRange {
      constructor(init) {
        super(heir);
        // Web IDL converts required dictionary members in lexicographic order.
        const container = (node) => {
          if (!isAttribute(node) && !native.nodeKind(node)) throw new TypeError('a container is not a node');
          return node;
        };
        const offset = (value) => {
          if (value === undefined) throw new TypeError('a range offset is required');
          return value >>> 0;
        };
        const endContainer = container(init.endContainer);
        const endOffset = offset(init.endOffset);
        const startContainer = container(init.startContainer);
        const startOffset = offset(init.startOffset);
        for (const node of each([startContainer, endContainer])) {
          if (isAttribute(node) || native.nodeKind(node) === 10)
            throw new DOMException('invalid range container', 'InvalidNodeTypeError');
        }
        keep(this, [startContainer, startOffset, endContainer, endOffset]);
      }
    }
    tag(StaticRange);
    let selecting = false;
    // Script hears of a new selection once, in a task.
    const selected = () => {
      if (selecting) return;
      selecting = true;
      native.task(() => {
        selecting = false;
        dispatch(document, new Event('selectionchange'), true);
      });
    };
    internals.selectionMoved = selected;
    const boundaryNode = (node) => isAttribute(node) ? attributeRoot(node) : node;
    class Range extends NodeRange {
      #attr;
      #id;
      static { liveAttribute = (range) => range.#attr; }
      constructor() {
        super(heir);
        keep(this, this.#id = rare(7).rangeNew(this, arguments[0] === only ? arguments[1] : undefined));
      }
      #set(how, node, offset) {
        const root = boundaryNode(node);
        const changed = rare(7).rangeSet(this.#id, how, root, offset);
        // An Attr is always both endpoints. Only update after validation succeeds.
        if (how < 8) this.#attr = root !== node ? node : undefined;
        if (changed) selected();
      }
      get commonAncestorContainer() { return this.#attr ?? rare(7).rangeGet(this.#id, 4); }
      setStart(node, offset) { need(arguments, 2); this.#set(0, node, offset); }
      setEnd(node, offset) { need(arguments, 2); this.#set(1, node, offset); }
      setStartBefore(node) { this.#set(2, node); }
      setStartAfter(node) { this.#set(4, node); }
      setEndBefore(node) { this.#set(3, node); }
      setEndAfter(node) { this.#set(5, node); }
      selectNode(node) { this.#set(6, node); }
      selectNodeContents(node) { this.#set(7, node); }
      collapse(toStart = false) { this.#set(8, null, toStart ? 1 : 0); }
      cloneRange() {
        const range = new Range();
        if (this.#attr) range.#set(7, this.#attr);
        else range.#set(9, null, this.#id);
        return range;
      }
      compareBoundaryPoints(how, other) {
        if (arguments.length < 2) throw new TypeError('2 arguments required');
        how = Math.trunc(Number(how)) & 65535;
        if (how > 3) throw new DOMException('there is no such comparison', 'NotSupportedError');
        return rare(7).rangeOrder(this.#id, how, other.#id);
      }
      comparePoint(node, offset) { need(arguments, 2); return rare(7).rangePoint(this.#id, boundaryNode(node), offset, 0); }
      isPointInRange(node, offset) { need(arguments, 2); return rare(7).rangePoint(this.#id, boundaryNode(node), offset, 1); }
      intersectsNode(node) { return rare(7).rangePoint(this.#id, boundaryNode(node), 0, 2); }
      cloneContents() { return rare(7).rangeTake(this.#id, 0); }
      extractContents() { return rare(7).rangeTake(this.#id, 1); }
      deleteContents() { rare(7).rangeTake(this.#id, 2); }
      #insert(node, surround) {
        const kind = this.#attr && native.nodeKind(node);
        if (surround && (kind === 9 || kind === 10 || kind === 11))
          throw new DOMException('invalid surrounding node', 'InvalidNodeTypeError');
        if (isAttribute(node) || kind)
          throw new DOMException('an attribute cannot be a parent or child', 'HierarchyRequestError');
        rare(7).rangeInsert(this.#id, node, surround);
      }
      insertNode(node) { this.#insert(node, false); }
      surroundContents(parent) { this.#insert(parent, true); }
      createContextualFragment(html) {
        return native.fragment(this.startContainer, html);
      }
      #boxes() {
        const all = rare(7).rangeRects(this.#id);
        if (all !== undefined) return Array.from({ length: all.length / 4 }, (_, i) => newRect(...each(listSlice(all, i * 4, i * 4 + 4))));
        // The host does not know: that of the element around it.
        const node = this.commonAncestorContainer;
        const element = node instanceof Element ? node : node?.parentElement;
        return element ? [boxOf(element)] : [];
      }
      getClientRects() { return asList('DOMRectList', this.#boxes()); }
      getBoundingClientRect() {
        const all = this.#boxes();
        const large = listFilter(all, (r) => r.width > 0 && r.height > 0);
        if (large.length === 0) return all[0] ?? newRect();
        const left = Math.min(...each(listMap(large, (r) => r.left)));
        const top = Math.min(...each(listMap(large, (r) => r.top)));
        return newRect(left, top, Math.max(...each(listMap(large, (r) => r.right))) - left, Math.max(...each(listMap(large, (r) => r.bottom))) - top);
      }
      toString() { return rare(7).rangeGet(this.#id, 6); }
      detach() {}
      // Makes it the selection, or nothing; returns whether that is possible.
      static select(range, backward) {
        const done = rare(7).select(range?.#id, backward);
        if (done) selected();
        return done;
      }
    }
    const { select } = Range;
    delete Range.select;
    for (const target of each([Range, Range.prototype])) {
      listEach(['START_TO_START', 'START_TO_END', 'END_TO_END', 'END_TO_START'], (name, value) =>
        defineProperty(target, name, { value, enumerable: true }));
    }
    tag(Range);
    const between = (a, i, b, j) => {
      const range = new Range();
      range.setStart(a, i);
      const other = range.cloneRange();
      other.setStart(b, j);
      const backward = a.getRootNode() === b.getRootNode() && range.compareBoundaryPoints(0, other) > 0;
      if (backward) range.setStart(b, j);
      range.setEnd(backward ? a : b, backward ? i : j);
      return [range, backward];
    };
    class Selection {
      constructor(key) { guard(key); }
      // `[range, whether the focus is its start]`, or nothing.
      get #now() {
        const now = rare(7).selection();
        return now && [now[2] ?? new Range(only, now[0]), now[1] === 2, now[1]];
      }
      #need() {
        const now = this.#now;
        if (!now) throw new DOMException('nothing is selected', 'InvalidStateError');
        return now;
      }
      get rangeCount() { return rare(7).selection() ? 1 : 0; }
      get isCollapsed() { return this.#now?.[0].collapsed ?? true; }
      get type() { return this.rangeCount ? (this.isCollapsed ? 'Caret' : 'Range') : 'None'; }
      get direction() {
        const now = this.#now;
        return !now || now[0].collapsed ? 'none' : ['none', 'forward', 'backward'][now[2]];
      }
      #end(focus) {
        const now = this.#now;
        if (!now) return [null, 0];
        const { 0: range, 1: backward } = now;
        return focus === backward ? [range.startContainer, range.startOffset] : [range.endContainer, range.endOffset];
      }
      get anchorNode() { return this.#end(false)[0]; }
      get anchorOffset() { return this.#end(false)[1]; }
      get focusNode() { return this.#end(true)[0]; }
      get focusOffset() { return this.#end(true)[1]; }
      get baseNode() { return this.anchorNode; }
      get baseOffset() { return this.anchorOffset; }
      get extentNode() { return this.focusNode; }
      get extentOffset() { return this.focusOffset; }
      getRangeAt(index) {
        const now = this.#now;
        if (!now || index >>> 0 !== 0) throw new DOMException('there is no such range', 'IndexSizeError');
        return now[0];
      }
      getComposedRanges(options) {
        const allowed = new Set();
        for (const root of each(pageSequence(options?.shadowRoots ?? []))) {
          if (!(root instanceof ShadowRoot)) throw new TypeError('expected a ShadowRoot');
          for (let r = root; r instanceof ShadowRoot && !allowed.has(r); r = r.host.getRootNode()) allowed.add(r);
        }
        const now = this.#now;
        if (!now) return [];
        const outside = (node, offset, end) => {
          for (;;) {
            const root = node.getRootNode();
            if (!(root instanceof ShadowRoot) || allowed.has(root)) return [node, offset];
            node = root.host.parentNode;
            offset = listIndexOf(node.childNodes, root.host) + end;
          }
        };
        const r = now[0];
        const a = outside(r.startContainer, r.startOffset, 0), b = outside(r.endContainer, r.endOffset, 1);
        return [new StaticRange({ startContainer: a[0], startOffset: a[1], endContainer: b[0], endOffset: b[1] })];
      }
      addRange(range) {
        if (!(range instanceof Range)) throw new TypeError('the parameter is not a Range');
        if (!rare(7).selection()) select(range, false);
      }
      removeRange(range) {
        if (!(range instanceof Range)) throw new TypeError('the parameter is not a Range');
        if (this.#now?.[0] !== range) throw new DOMException('the range is not selected', 'NotFoundError');
        select();
      }
      removeAllRanges() { if (rare(7).selection()) select(); }
      empty() { this.removeAllRanges(); }
      collapse(node, offset = 0) {
        if (node == null) return this.removeAllRanges();
        const range = new Range();
        range.setStart(node, offset);
        range.collapse(true);
        select(range, false);
      }
      setPosition(node, offset) { this.collapse(node, offset); }
      #toEnd(start) {
        const range = this.#need()[0].cloneRange();
        range.collapse(start);
        select(range, false);
      }
      collapseToStart() { this.#toEnd(true); }
      collapseToEnd() { this.#toEnd(false); }
      extend(node, offset = 0) {
        this.#need();
        select(...each(between(this.anchorNode, this.anchorOffset, node, offset)));
      }
      selectAllChildren(node) {
        const range = new Range();
        range.setStart(node, 0);
        range.setEnd(node, node.childNodes.length);
        select(range, false);
      }
      setBaseAndExtent(a, i, b, j) { select(...each(between(a, i, b, j))); }
      deleteFromDocument() { this.#now?.[0].deleteContents(); }
      containsNode(node, partly = false) { return rare(7).selectionHas(node, partly); }
      // Moving by characters, words and lines takes layout.
      modify(alter, direction, granularity) {
        const lower = (v) => apply(toLowerCase, asText(v), []);
        if (rare(7).edit(14, lower(alter), lower(direction), lower(granularity))) selected();
      }
      toString() { return `${this.#now?.[0] ?? ''}`; }
    }
    tag(Selection);
    const selection = new Selection(only);
    return { AbstractRange, NodeRange, StaticRange, Range, Selection, selection };
  });
  const getSelection = () => values.selection ?? (the('Selection'), values.selection);

  // ----- the document -----

  // A document without a window, for `createHTMLDocument` and `DOMParser`: to
  // native code a fragment. Its scripts never run. With it, what is only known
  // here: `implementation` and `sheets`.
  const inert = new WeakMap();
  // Of a document or a shadow tree; with `one` only what is on top.
  const elementsAt = (root, x, y, one) => {
    if (inert.has(root)) return [];
    x = Number(x);
    y = Number(y);
    if (!Number.isFinite(x) || !Number.isFinite(y)) throw new TypeError('the place is not a number');
    return x < 0 || y < 0 || x > innerWidth || y > innerHeight ? [] : rare(8).elementsAt(x, y, root, one);
  };
  const XHTML = 'http://www.w3.org/1999/xhtml';
  inlineStyle(HTMLElement.prototype, XHTML);
  const inertDocument = (markup, type = 'text/html', url = undefined, title = undefined) => {
    const doc = rare(5).parseDocument(markup, type, url, title);
    if (doc === undefined) throw new TypeError(`there are no documents of the type ${type}`);
    return dressInert(doc, the(type === 'text/html' ? 'HTMLDocument' : 'XMLDocument').prototype);
  };
  const setBody = function (body) {
    if (body !== null && !(body instanceof HTMLElement)) throw new TypeError('the parameter is not an HTMLElement');
    const root = this.documentElement;
    if (!['body', 'frameset'].includes(body?.localName) || !root) {
      throw new DOMException('that cannot be the body of the document', 'HierarchyRequestError');
    }
    const old = this.body;
    if (old === body) return;
    if (old) root.replaceChild(body, old);
    else root.appendChild(body);
  };
  defineProperty(Document.prototype, 'body', {
    ...getOwnPropertyDescriptor(Document.prototype, 'body'), set: setBody,
  });
  const noLocation = { get: () => null, set() {}, enumerable: true };
  const dressInert = (doc, prototype) => {
    inert.set(doc, {});
    if (getPrototypeOf(doc) !== prototype) setPrototypeOf(doc, prototype);
    return defineProperty(doc, 'location', noLocation);
  };
  // What this document shares with the others of its origin to do with a
  // document what only its own prelude can: the check of a text and what comes
  // of it are one document's. Undefined for a document of this one.
  const ownDocument = internals.ownDocument = (doc) => doc === document || inert.has(doc);
  const elsewhere = (doc) => {
    if (ownDocument(doc)) return undefined;
    const kin = native.kinOf?.(0, doc)?.internals;
    if (kin === undefined || !kin.ownDocument(doc)) throw new TypeError('Illegal invocation');
    return kin;
  };
  // `document.open`, `write` and `close`.
  const canWrite = (doc) => {
    if (doc.contentType !== 'text/html') throw new DOMException('script cannot write XML documents', 'InvalidStateError');
  };
  const openDocument = () => {
    const url = rare(8).mayOpen(document);
    if (url === null) return;
    // Those of the engine are attached to other objects.
    const nodes = native.heardNodes();
    for (let i = 0, target; i < nodes.length; i++) {
      if (typeof nodes[i] === 'string') forgetListeners.attribute(target, nodes[i]);
      else forgetListeners(target = nodes[i]);
    }
    forgetListeners(document);
    forgetListeners(window);
    // What the last `<body>` has said to the window goes with it.
    onName.told = create(null);
    rare(5).openDocument(document, url);
    if (url !== href) {
      href = url;
      splitUrl();
    }
  };
  // Documents that nobody shows are parsed as a whole, and before `close` only
  // when the text has doubled, as the time for it would be quadratic.
  const writtenInert = new WeakMap();
  const parseInert = (doc, state) => {
    state.parsed = state.text.length;
    doc.replaceChildren();
    // These documents are fragments, which cannot take a doctype.
    for (const node of each([...each(rare(5).parseDocument(state.text, 'text/html').childNodes)])) {
      if (node.nodeType !== 10) doc.appendChild(node);
    }
  };
  const writeInert = (doc, text) => {
    if (!writtenInert.has(doc)) doc.open();
    const state = writtenInert.get(doc);
    state.text += text;
    if (state.text.length >= 2 * state.parsed) parseInert(doc, state);
  };
  section('DOMImplementation DOMParser XMLSerializer', () => {
    class DOMImplementation {
      #document;
      constructor(key, doc) { guard(key); this.#document = doc; }
      hasFeature() { return true; }
      createHTMLDocument(title) {
        return title === undefined ? inertDocument('<!DOCTYPE html>', undefined, 'about:blank')
          : inertDocument('<!DOCTYPE html><title></title>', undefined, 'about:blank', `${title}`);
      }
      createDocument(ns, name, doctype = null) {
        need(arguments, 2);
        if (ns === undefined || ns === '') ns = null;
        if (doctype !== null && !(doctype instanceof DocumentType)) throw new TypeError('the parameter is not a DocumentType');
        const type = ns === XHTML ? 'application/xhtml+xml' : ns === 'http://www.w3.org/2000/svg' ? 'image/svg+xml' : 'application/xml';
        // Anew, as it may be of another document.
        if (doctype !== null) doctype = rare(5).doctype(doctype.nodeName, rare(5).doctypePart(doctype, 0), rare(5).doctypePart(doctype, 1));
        const root = name === null || name === '' ? null : document.createElementNS(ns, name);
        const doc = native.documentOf(doctype, type);
        if (root) doc.appendChild(root);
        return dressInert(doc, the('XMLDocument').prototype);
      }
      createDocumentType(name, publicId, systemId) {
        need(arguments, 3);
        return native.madeBy(this.#document, rare(5).doctype(name, publicId, systemId));
      }
    }
    tag(DOMImplementation);
    const implementation = new DOMImplementation(only, document);
    class DOMParser {
      parseFromString(text, type) {
        return inertDocument(typed('TrustedHTML', text, 'DOMParser parseFromString'), `${type}`);
      }
    }
    tag(DOMParser);
    class XMLSerializer {
      serializeToString(node) {
        if (!isNode(node)) throw new TypeError('the parameter is not a node');
        return rare(5).serializeXml(node);
      }
    }
    tag(XMLSerializer);
    return { DOMImplementation, DOMParser, XMLSerializer, implementation };
  });
  define(Document, {
    parseHTMLUnsafe(html) {
      // Not like a parsed document: with the shadow roots it declares.
      const doc = inertDocument('');
      native.setMarkup(doc.documentElement, html, true, 'Document parseHTMLUnsafe');
      return doc;
    },
  });

  const cookies = new Map();
  const takes = (name, value) => (name.startsWith('--') || cssNameSet().has(name)) && native.cssValue(name, value) !== undefined;
  // The condition of `@supports`: whether it holds, and `null` for what is
  // none.
  const supported = (text, depth = 0) => {
    let rest = text.trim();
    let result = null;
    let joint = null;
    while (depth < 50) {
      const not = /^not(?=\s)/i.test(rest);
      if (not) rest = rest.slice(3).trim();
      const name = /^[\w-]*(?=\()/.exec(rest)?.[0].toLowerCase();
      const end = name === undefined ? -1 : findCss(rest.slice(name.length + 1), ')');
      if (end < 0) return null;
      const inner = rest.slice(name.length + 1, name.length + 1 + end);
      rest = rest.slice(name.length + end + 2).trim();
      let one = false;
      if (name === 'selector') one = native.selectorText(inner, false, true) !== undefined;
      else if (name === '') {
        const property = /^\s*(-{0,2}[a-z][\w-]*)\s*:\s*\S/i.exec(inner)?.[1].toLowerCase();
        one = property ? takes(property, inner.slice(inner.indexOf(':') + 1).replace(/!\s*important\s*$/i, '')) : supported(inner, depth + 1);
        if (one === null) return null;
      }
      if (not) one = !one;
      result = joint === null ? one : joint === 'and' ? result && one : result || one;
      if (rest === '') return result;
      const next = /^(and|or)(?=\s)/i.exec(rest)?.[1].toLowerCase();
      if (!next || not || (joint !== null && joint !== next)) return null;
      joint = next;
      rest = rest.slice(next.length).trim();
    }
    return null;
  };
  const CSS = {
    [Symbol.toStringTag]: 'CSS',
    escape: (value) => `${value}`.replace(/[^]/gu, (c, i, all) => {
      const code = c.codePointAt(0);
      if (code === 0) return '\uFFFD';
      if (code < 32 || code === 127 || (/\d/.test(c) && (i === 0 || (i === 1 && all[0] === '-')))) {
        return `\\${code.toString(16)} `;
      }
      if (c === '-' && all.length === 1) return '\\-';
      return code >= 128 || /[\w-]/.test(c) ? c : `\\${c}`;
    }),
    supports(property, value) {
      property = `${property}`;
      if (value !== undefined) return takes(property.startsWith('--') ? property : property.toLowerCase(), `${value}`);
      return (supported(property) ?? supported(`(${property})`)) === true;
    },
  };
  for (const { 0: name, 1: words } of each([['Element', 'slot before after replaceWith remove prepend append replaceChildren'],
    ['Document', 'fullscreen prepend append replaceChildren'], ['DocumentFragment', 'prepend append replaceChildren'],
    ['CharacterData', 'before after replaceWith remove'], ['DocumentType', 'before after replaceWith remove']])) {
    const value = { __proto__: null };
    for (const word of each(words.split(' '))) value[word] = true;
    defineProperty(window[name].prototype, Symbol.unscopables, { value, configurable: true });
  }
  const registered = new Set();
  define(CSS, {
    registerProperty(definition) {
      need(arguments, 1);
      let { inherits, initialValue, name, syntax = '*' } = Object(definition);
      if (name === undefined || inherits === undefined) throw new TypeError(`'${name === undefined ? 'name' : 'inherits'}' is required`);
      name = `${name}`;
      syntax = `${syntax}`;
      if (initialValue !== undefined) initialValue = `${initialValue}`;
      if (!begins(name, '--') || name.length < 3) throw new DOMException(`'${name}' is not the name of a custom property`, 'SyntaxError');
      if (registered.has(name)) throw new DOMException(`'${name}' is registered already`, 'InvalidModificationError');
      if (!rare(8).registerProperty(name, syntax, !!inherits, initialValue)) {
        throw new DOMException('the syntax or the initial value is invalid', 'SyntaxError');
      }
      registered.add(name);
    },
  });
  const legacyEvents = {
    __proto__: null, svgevents: 'Event',
  };
  // Not `TouchEvent`: there is no touch screen, which pages also ask this way.
  for (const name of each(('Event UIEvent MouseEvent KeyboardEvent FocusEvent CompositionEvent CustomEvent MessageEvent '
    + 'StorageEvent HashChangeEvent BeforeUnloadEvent DragEvent').split(' '))) legacyEvents[name.toLowerCase()] = name;
  for (const name of each(['Event', 'UIEvent', 'MouseEvent'])) legacyEvents[`${name.toLowerCase()}s`] = name;
  legacyEvents.htmlevents = 'Event';
  legacyEvents.textevent = 'TextEvent';
  // SameObject even after native cache eviction. Keep inert documents weak
  // and use the owning realm's map for a borrowed getter across frames.
  const allCollections = new WeakMap();
  const documentAll = internals.documentAll = (doc) => {
    const other = elsewhere(doc);
    if (other !== undefined) return other.documentAll(doc);
    if (!allCollections.has(doc)) allCollections.set(doc, rare(5).elementSet(doc, 7));
    return allCollections.get(doc);
  };
  // By the numbers in `collections.rs`.
  const list = (set) => ({
    get() { return rare(5).elementSet(this, set); },
    enumerable: true,
    configurable: true,
  });
  defineProperties(Document.prototype, {
    images: list(0), forms: list(1), links: list(2), scripts: list(3), embeds: list(4), plugins: list(4),
    anchors: list(5), applets: list(6),
    all: { get() { return documentAll(this); }, enumerable: true, configurable: true },
  });
  const localNameOf = getOwnPropertyDescriptor(Element.prototype, 'localName').get;
  // `document.write`. The text is put together only here, so that what was
  // checked is what is written.
  const writeParts = internals.writeParts = (doc, parts, end) => {
    const other = elsewhere(doc);
    if (other !== undefined) return other.writeParts(doc, parts, end);
    let text = '';
    if (needsTypes()) text = internals.typedParts(parts, end === '' ? 'Document write' : 'Document writeln', doc);
    else for (let i = 0; i < parts.length; i++) text += `${parts[i]}`;
    text += end;
    canWrite(doc);
    if (inert.has(doc)) return writeInert(doc, text);
    const kind = rare(5).writeKind(document);
    if (kind === 2) return native.log(3, 'document.write of a script that came after loading; ignored');
    if (kind === 1) openDocument();
    if (!rare(5).write(document, text)) native.log(3, 'document.write puts its markup behind the running script');
  };
  internals.openWindow = (...args) => window.open(...each(args));
  internals.openHere = (doc) => {
    canWrite(doc);
    if (inert.has(doc)) {
      writtenInert.set(doc, { text: '', parsed: 0 });
      doc.replaceChildren();
    } else openDocument();
  };
  internals.closeHere = (doc) => {
    canWrite(doc);
    if (!inert.has(doc)) rare(5).closeDocument(document);
    else if (writtenInert.has(doc)) {
      parseInert(doc, writtenInert.get(doc));
      writtenInert.delete(doc);
    }
  };
  define(Document.prototype, {
    // If the embedder has no cookies, they are kept for the lifetime of the
    // page and never sent.
    get cookie() {
      if (inert.has(this)) return '';
      return native.cookie() ?? listMap([...each(cookies)], ({ 0: k, 1: v }) => (k ? `${k}=${v}` : v)).join('; ');
    },
    set cookie(text) {
      text = `${text}`;
      if (inert.has(this) || native.cookie(text)) return;
      const [pair, ...attributes] = each(text.split(';'));
      const at = pair.indexOf('=');
      const name = at < 0 ? '' : pair.slice(0, at).trim();
      const gone = listSome(attributes, (a) => {
        const { 0: k, 1: v = '' } = a.split('=');
        const key = k.trim().toLowerCase();
        return (key === 'max-age' && Number(v) <= 0) || (key === 'expires' && Date.parse(v) <= Date.now());
      });
      if (gone) cookies.delete(name);
      else if (cookies.size < 200 && pair.length < 4096) cookies.set(name, pair.slice(at + 1).trim());
    },
    get referrer() { return inert.has(this) ? '' : rare(8).player(5); },
    get domain() { return inert.has(this) ? '' : parts.hostname; },
    set domain(v) {},
    get characterSet() { return native.encoding(this); },
    get charset() { return this.characterSet; },
    get inputEncoding() { return this.characterSet; },
    get contentType() { return native.contentType(this); },
    get lastModified() { return new Date(timeOrigin).toLocaleString('en-US'); },
    get visibilityState() { return inert.has(this) ? 'hidden' : 'visible'; },
    get hidden() { return inert.has(this); },
    get webkitHidden() { return inert.has(this); },
    get webkitVisibilityState() { return inert.has(this) ? 'hidden' : 'visible'; },
    get rootElement() {
      const root = this.documentElement;
      return root?.namespaceURI === svgSpace && root.localName === 'svg' ? root : null;
    },
    get fullscreenElement() { return fullscreenIn(this); },
    get pointerLockElement() { return seenIn(pointerLock.made?.element() ?? null, this); },
    get fullscreen() { return fullscreenIn(this) !== null; },
    get webkitFullscreenEnabled() { return this === document && rare(8).fullscreen(1); },
    get webkitFullscreenElement() { return fullscreenIn(this); },
    get webkitCurrentFullScreenElement() { return fullscreenIn(this); },
    get webkitIsFullScreen() { return fullscreenIn(this) !== null; },
    webkitExitFullscreen() { whenSettled(fullscreen().leave(this), undefined, () => {}); },
    webkitCancelFullScreen() { whenSettled(fullscreen().leave(this), undefined, () => {}); },
    get fullscreenEnabled() { return this === document && rare(8).fullscreen(1); },
    // Made with the first film that goes there.
    get pictureInPictureElement() { return this === document ? internals.small?.film() ?? null : null; },
    get pictureInPictureEnabled() { return this === document; },
    get activeElement() {
      if (inert.has(this)) return null;
      const active = native.focused(0);
      return active === null ? this.body : native.retarget(active, document);
    },
    get scrollingElement() {
      if (this.compatMode !== 'BackCompat') return this.documentElement;
      const body = this.body;
      if (!body || body.localName !== 'body') return null;
      // CSSOM View: a potentially scrollable body has its own scroll box.
      const scrollable = (el) => {
        const display = native.computed(el, 'display');
        const clips = (v) => v && v !== 'visible' && v !== 'clip';
        return display !== 'none' && display !== 'contents'
          && clips(native.computed(el, 'overflow-x')) && clips(native.computed(el, 'overflow-y'));
      };
      return !inert.has(this) && scrollable(body.parentElement) && scrollable(body) ? null : body;
    },
    get dir() { return this.documentElement?.dir ?? ''; },
    set dir(v) { if (this.documentElement) putAttr(this.documentElement, 'dir', v); },
    get designMode() { return this === document && rare(7).edit(5) ? 'on' : 'off'; },
    set designMode(v) {
      v = apply(toLowerCase, `${v}`, []);
      if (this === document && (v === 'on' || v === 'off')) rare(7).edit(6, v === 'on');
    },
    get doctype() {
      for (let n = this.firstChild; n; n = n.nextSibling) if (n.nodeType === 10) return n;
      return null;
    },
    get implementation() {
      const own = inert.get(this);
      if (own) return own.implementation ??= new (the('DOMImplementation'))(only, this);
      return values.implementation ?? (the('DOMImplementation'), values.implementation);
    },
    get styleSheets() {
      const all = listFilter(listMap(listFilter([...each(this.querySelectorAll('style, link[rel~="stylesheet" i]'))], (e) => !listSome(adopted, (a) => a.style === e)), sheetOf), Boolean);
      return asList('StyleSheetList', all);
    },
    get adoptedStyleSheets() { return inert.has(this) ? inert.get(this).sheets ??= [] : adoptedBy(document).proxy; },
    set adoptedStyleSheets(v) {
      if (inert.has(this)) inert.get(this).sheets = [...each(v)];
      else adoptedBy(document).replace(v);
    },
    get fonts() { the('FontFace'); return internals.documentFonts(); },
    get timeline() { return { currentTime: native.now() }; },
    hasFocus() { return !inert.has(this); },
    createEvent(kind) {
      const name = legacyEvents[`${kind}`.toLowerCase()];
      if (!name) throw new DOMException(`there are no events of the kind ${kind}`, 'NotSupportedError');
      const event = new (the(name))('');
      internals.uninitialized(event);
      return event;
    },
    createRange() {
      const range = new (the('Range'))();
      if (this !== document) range.setStart(this, 0);
      return range;
    },
    createTreeWalker(root, show = 0xffffffff, filter = null) { return new (the('TreeWalker'))(only, root, show, filter); },
    createNodeIterator(root, show = 0xffffffff, filter = null) { return new (the('NodeIterator'))(only, root, show, filter); },
    createAttribute(name) {
      need(arguments, 1);
      name = `${name}`;
      if (!/^[^\0\t\n\f\r /=>]+$/.test(name)) throw new DOMException('that is no name of an attribute', 'InvalidCharacterError');
      return new (the('Attr'))(only, null, this.contentType === 'text/html' ? name.toLowerCase() : name, '');
    },
    createCDATASection(text) {
      need(arguments, 1);
      if (this.contentType === 'text/html') throw new DOMException('HTML documents have no CDATA sections', 'NotSupportedError');
      text = `${text}`;
      if (text.includes(']]>')) throw new DOMException('the text would end the section', 'InvalidCharacterError');
      return native.madeBy(this, rare(5).nodeOf(4, text));
    },
    createProcessingInstruction(target, data) {
      if (!xmlName.test(target = `${target}`)) throw new DOMException('the target is not a name', 'InvalidCharacterError');
      return native.madeBy(this, rare(5).nodeOf(7, data, target));
    },
    importNode(node, deep = false) {
      need(arguments, 1);
      const copy = node.cloneNode(deep);
      native.adopt(this, copy);
      native.madeBy(this, copy);
      if (this === document) upgradeTree(copy);
      return copy;
    },
    adoptNode(node) {
      if (inert.has(node) || node?.nodeType === 9) throw new DOMException('a document belongs to no other', 'NotSupportedError');
      if (node instanceof ShadowRoot) throw new DOMException('a shadow root stays with its host', 'HierarchyRequestError');
      if (native.adopt(this, node)) return native.madeBy(this, node);
      const from = node.ownerDocument;
      node.parentNode?.removeChild(node);
      native.madeBy(this, node);
      if (from !== this && definitions.size > 0) {
        for (const element of each(native.customElements(node))) {
          const adopted = upgraded.get(element)?.adopted;
          if (adopted) guarded(() => apply(adopted, element, [from, this]));
        }
      }
      return node;
    },
    getElementsByName(name) {
      need(arguments, 1);
      return native.byName(this, `${name}`);
    },
    getElementsByTagNameNS(ns, name) {
      need(arguments, 2);
      return byNamespace(this, ns, name);
    },
    getSelection() { return inert.has(this) ? null : getSelection(); },
    elementFromPoint(x, y) { return elementsAt(this, x, y, true)[0] ?? null; },
    elementsFromPoint(x, y) { return elementsAt(this, x, y, false); },
    // The character at a place, as far as the host knows where text is.
    caretPositionFromPoint(x, y) {
      const element = this.elementFromPoint(x, y);
      if (!element) return null;
      const range = this.createRange();
      const hit = (node, from, to) => {
        range.setStart(node, from);
        range.setEnd(node, to);
        return listFind([...each(range.getClientRects())], (r) => x >= r.left && x <= r.right && y >= r.top && y <= r.bottom);
      };
      for (const node of each(element.childNodes)) {
        if (node.nodeType !== 3 || node.length === 0 || !hit(node, 0, node.length)) continue;
        // Halves what is left as long as one half has the place in it.
        let from = 0;
        let to = node.length;
        while (to - from > 1) {
          const middle = (from + to) >> 1;
          if (hit(node, from, middle)) to = middle;
          else from = middle;
        }
        const box = hit(node, from, to);
        return new (the('CaretPosition'))(only, node, box && x > (box.left + box.right) / 2 ? to : from);
      }
      return new (the('CaretPosition'))(only, element, 0);
    },
    execCommand(name, ui = false, value = '') { return this === document && internals.runCommand(`${name}`, value); },
    queryCommandSupported(name) { return rare(7).edit(7, `${name}`); },
    queryCommandEnabled(name) { return this === document && internals.canCommand(`${name}`); },
    exitFullscreen() { return fullscreen().leave(this); },
    exitPointerLock() { if (this === document) pointerLock.made?.leave(); },
    async exitPictureInPicture() {
      the('PictureInPictureWindow');
      return internals.small.leave();
    },
    write(...text) { writeParts(this, text, ''); },
    writeln(...text) { writeParts(this, text, '\n'); },
    open(...args) {
      if (args.length > 2) return (elsewhere(this) ?? internals).openWindow(...each(args));
      (elsewhere(this) ?? internals).openHere(this);
      return this;
    },
    close() { (elsewhere(this) ?? internals).closeHere(this); },
    clear() {},
  });

  for (const { 0: name, 1: attribute } of each([['fgColor', 'text'], ['linkColor', 'link'], ['vlinkColor', 'vlink'],
    ['alinkColor', 'alink'], ['bgColor', 'bgcolor']])) {
    accessor(Document.prototype, name,
      function get() { return (this.body && ownAttr(this.body, attribute)) ?? ''; },
      function set(v) { if (this.body) putAttr(this.body, attribute, v === null ? '' : v); });
  }
  section('FontFace FontFaceSet FontFaceSetLoadEvent', () => {
    // The host owns the rules and font bytes. Only materialize faces on demand.
    const LOAD = 0, SHOW = 1, HIDE = 2;
    let last = 0;
    // Who waits for an answer of the host, and the faces that are shown, by number.
    const waiting = new Map();
    const shown = new Map();
    let stateOf;
    const failed = (name) => new DOMException(name === 'SyntaxError' ? 'the font cannot be read' : 'the font could not be loaded', name);
    const settle = (face, done, name = 'NetworkError') => {
      const s = stateOf(face);
      s.status = done ? 'loaded' : 'error';
      s.source = null;
      if (!done) s.order = null;
      if (fontSet.has(face)) {
        listPush((done ? came : lost), face);
        if (done) show(face);
        internals.fontsChanged();
      }
      if (done) s.resolve(face);
      else s.reject(failed(name));
    };
    const start = (face) => {
      const s = stateOf(face);
      if (s.status !== 'unloaded') return;
      s.status = 'loading';
      if (fontSet.has(face)) internals.fontsChanged();
      const isFile = typeof s.source !== 'string';
      // A copy, as the page may write into its own.
      s.order = [s.family, isFile ? s.source.slice() : s.source, [s.style, s.weight, s.stretch, s.unicodeRange, s.display]];
      const { 0: family, 1: from, 2: about } = s.order;
      const done = rare(8).scriptFont(s.number, LOAD, family, from, about);
      if (done !== undefined) return settle(face, done, isFile ? 'SyntaxError' : 'NetworkError');
      waiting.set(s.number, (now) => settle(face, now));
    };
    const show = (face) => {
      const s = stateOf(face);
      const { number, order } = s;
      if (rare(8).scriptFont(number, SHOW)) {
        shown.set(number, face);
        return;
      }
      // The host gives away what is not shown if it needs the room. Then it is loaded once more.
      if (!order || s.again) return;
      s.again = true;
      const end = (now) => {
        s.again = false;
        if (now && fontSet.has(face) && rare(8).scriptFont(number, SHOW)) shown.set(number, face);
        internals.fontsChanged();
      };
      const { 0: family, 1: from, 2: about } = order;
      const done = rare(8).scriptFont(number, LOAD, family, from, about);
      if (done === undefined) waiting.set(number, end);
      else end(done);
    };
    const hide = (face) => {
      const { number } = stateOf(face);
      if (shown.delete(number)) rare(8).scriptFont(number, HIDE);
    };
    class FontFace {
      #s;
      constructor(family, source, descriptors = undefined, key = undefined) {
        need(arguments, 2);
        const isFile = source instanceof ArrayBuffer || ArrayBuffer.isView(source);
        const text = (key, fallback) => { const v = descriptors?.[key]; return v === undefined ? fallback : `${v}`; };
        const s = this.#s = {
          css: key === only, number: key === only ? 0 : ++last, status: 'unloaded', family: `${family}`, source: isFile ? bytesOf(source) : `${source}`,
          style: text('style', 'normal'), weight: text('weight', 'normal'), stretch: text('stretch', 'normal'),
          unicodeRange: text('unicodeRange', 'U+0-10FFFF'), display: text('display', 'auto'),
          variant: text('variant', 'normal'), featureSettings: text('featureSettings', 'normal'),
          variationSettings: text('variationSettings', 'normal'), ascentOverride: text('ascentOverride', 'normal'),
          descentOverride: text('descentOverride', 'normal'), lineGapOverride: text('lineGapOverride', 'normal'),
          sizeAdjust: text('sizeAdjust', '100%'),
        };
        s.loaded = new Promise((resolve, reject) => { s.resolve = resolve; s.reject = reject; });
        // Nobody has to look at it.
        whenSettled(s.loaded, undefined, () => {});
        if (key === only) return;
        if (isFile) start(this);
        else if (!/^\s*(?:url|local)\(/i.test(s.source)) settle(this, false, 'SyntaxError');
      }
      get status() { return this.#s.status; }
      get loaded() { return this.#s.loaded; }
      load() {
        if (this.#s.css) requestFace(this);
        else start(this);
        return this.#s.loaded;
      }
      static { stateOf = (face) => face.#s; }
    }
    // What is changed after the font was loaded changes nothing any more.
    for (const key of each(['family', 'style', 'weight', 'stretch', 'unicodeRange', 'display', 'variant', 'featureSettings',
      'variationSettings', 'ascentOverride', 'descentOverride', 'lineGapOverride', 'sizeAdjust'])) {
      accessor(FontFace.prototype, key,
        function get() { return stateOf(this)[key]; },
        function set(v) { stateOf(this)[key] = `${v}`; });
    }
    tag(FontFace);

    class FontFaceSet extends EventTarget {
      constructor(key) { super(); guard(key); }
    }
    tag(FontFaceSet);
    defineHandlers([FontFaceSet.prototype], ['loading', 'loadingdone', 'loadingerror']);
    const fonts = new FontFaceSet(only);
    const fontSet = new Set();
    let came = [];
    let lost = [];
    // Fulfilled when the document has loaded and no font is on its way; a new
    // one each time that more fonts load.
    let ready;
    let done = null;
    let loading = false;
    const wait = () => {
      ready = new Promise((resolve) => { done = resolve; });
    };
    const transition = () => {
      // A host can defer ready until first layout, even if none of its
      // declared faces turns out to be needed.
      const pending = rare(8).fontsLoading(0);
      let now = (pending && !css.length) || listSome(css, (face) => stateOf(face).status === 'loading');
      fontSet.forEach((face) => { now ||= stateOf(face).status === 'loading'; });
      if ((now || came.length || lost.length) && !loading) {
        loading = true;
        if (done === null) wait();
        native.task(() => dispatch(fonts, fontEvent('loading'), true));
      }
      if (now || pending || document.readyState !== 'complete') return;
      if (done !== null) done(fonts);
      done = null;
      const { 0: here, 1: gone } = [came, lost];
      came = [];
      lost = [];
      if (!loading) return;
      loading = false;
      native.task(() => {
        dispatch(fonts, fontEvent('loadingdone', here), true);
        if (gone.length > 0) dispatch(fonts, fontEvent('loadingerror', gone), true);
      });
    };
    internals.fontAnswered = (number, now) => {
      const settled = waiting.get(number);
      waiting.delete(number);
      settled?.(now);
    };
    const FontFaceSetLoadEvent = eventClass('FontFaceSetLoadEvent', Event, { fontfaces: [] });
    const fontEvent = (type, fontfaces = []) => new FontFaceSetLoadEvent(type, { fontfaces: freeze(fontfaces) });
    // A rule can move when another sheet arrives. Keep the same object and
    // promise, including for several ranges of the same family and weight.
    let css = [], byRule = new Map(), connected = new Map(), observed = false;
    const sync = (rows = rare(8).fontsFor()) => {
      observed = true;
      const next = new Map(), counts = new Map();
      css = [];
      byRule = new Map();
      for (let i = 0; i < rows.length; i += 7) {
        const rule = rows[i], family = rows[i + 2], style = rows[i + 3], weight = rows[i + 4];
        const unicodeRange = rows[i + 5], status = rows[i + 6];
        const key = rows[i + 1] + ':' + style + ':' + weight + ':' + unicodeRange + ':' + family;
        const n = counts.get(key) ?? 0;
        counts.set(key, n + 1);
        const id = n + ':' + key;
        let face = connected.get(id);
        const known = face !== undefined;
        if (known) connected.delete(id);
        else face = new FontFace(family, '', { __proto__: null, style, weight, unicodeRange }, only);
        const s = stateOf(face);
        s.rule = rule;
        if (s.status !== status && s.status !== 'loaded' && s.status !== 'error') {
          if (status === 'loaded' || status === 'error') {
            if (known) listPush(status === 'loaded' ? came : lost, face);
            if (status === 'loaded') s.resolve(face);
            else s.reject(failed('NetworkError'));
          }
          if (status !== 'unloaded') s.status = status;
        }
        next.set(id, face);
        byRule.set(rule, face);
        listPush(css, face);
      }
      // Only rules that disappeared are left in the old map.
      for (const face of each(connected.values())) {
        if (stateOf(face).status === 'loading') {
          settle(face, false);
          listPush(lost, face);
        }
      }
      connected = next;
      transition();
    };
    const requestFace = (face) => {
      const s = stateOf(face);
      if (s.status !== 'unloaded') return;
      sync();
      if (s.status !== 'unloaded') return;
      if (byRule.get(s.rule) !== face) return settle(face, false);
      s.status = 'loading';
      transition();
      const rows = rare(8).fontsFor(s.rule);
      sync(rows);
      if (s.status === 'loading' && !listSome(rows, (v, i) =>
        i % 7 === 0 && v === s.rule && rows[i + 6] === 'loading')) {
        settle(face, false);
        listPush(lost, face);
        transition();
      }
    };
    internals.fontsChanged = () => observed ? sync() : transition();
    internals.documentFonts = () => {
      if (!observed) sync();
      return fonts;
    };
    const members = () => {
      sync();
      return listConcat(css, [...each(fontSet)]);
    };
    wait();
    defineHandlers([fonts], ['loading', 'loadingdone', 'loadingerror']);

    // The faces for a text in a font. With a number, they are loaded; nothing
    // if that takes a while.
    const facesFor = (font, text, number) => {
      const f = canvas2d().parseFont(`${font}`, null);
      if (f === null) throw new DOMException(`'${font}' is not a font`, 'SyntaxError');
      text = `${text}`;
      const list = rare(8).fontsFor(f.size, f.weight, f.italic, f.families, text, number);
      sync();
      if (list === undefined) return undefined;
      const out = [];
      for (let i = 0; i < list.length; i += 6) {
        let face = list[i] === 0 ? byRule.get(list[i + 5]) : shown.get(list[i]);
        // Embedders without a rule list can still answer a text query.
        if (list[i] === 0 && !face && list[i + 1]) {
          face = new FontFace(list[i + 2], 'local(x)', { style: list[i + 3], weight: list[i + 4] }, only);
          stateOf(face).css = false;
          settle(face, true);
        }
        if (!face && !list[i + 1]) listPush(out, { here: false });
        if (face !== undefined) listPush(out, { face, here: list[i + 1] });
      }
      return out;
    };
    const plainName = (name) => name.trim().replace(/^["']|["']$/g, '').toLowerCase();
    // Those of script that are not here yet; they count whatever their range is.
    const onTheirWay = (font) => {
      const f = canvas2d().parseFont(`${font}`, null);
      if (f === null) return [];
      const names = listMap(f.families.split(','), plainName);
      return listFilter([...each(fontSet)], (face) => stateOf(face).status === 'loading' && names.includes(plainName(stateOf(face).family)));
    };
    const mine = (face) => {
      if (!(face instanceof FontFace)) throw new TypeError('not a FontFace');
      return face;
    };
    define(FontFaceSet.prototype, {
      get status() { sync(); return loading ? 'loading' : 'loaded'; },
      get ready() { sync(); return ready; },
      check(font, text = ' ') {
        need(arguments, 1);
        return listEvery(facesFor(font, text, 0), (f) => f.here) && onTheirWay(font).length === 0;
      },
      async load(font, text = ' ') {
        need(arguments, 1);
        const number = ++last;
        const answer = new Promise((resolve) => { waiting.set(number, resolve); });
        try {
          font = `${font}`;
          text = `${text}`;
          // Even a synchronous host can finish in this call. Start the new
          // ready cycle before it does, and keep the original matched objects.
          const matches = facesFor(font, text, 0);
          for (const match of each(matches)) {
            if (!match.face || match.here) continue;
            const s = stateOf(match.face);
            if (s.css && s.status === 'unloaded') s.status = 'loading';
          }
          transition();
          const requested = facesFor(font, text, number);
          if (requested === undefined) {
            // A particular load need not wait for unrelated fonts. Older
            // embedders only have the aggregate callback.
            if (matches.length && listEvery(matches, (m) => m.face && stateOf(m.face).css)) {
              return await Promise.all(listMap(matches, (m) => stateOf(m.face).loaded));
            }
            await answer;
          }
        } finally {
          waiting.delete(number);
        }
        await Promise.all(listMap(onTheirWay(font), (face) => stateOf(face).loaded));
        const found = facesFor(font, text, 0);
        if (!listEvery(found, (f) => f.here)) throw failed('NetworkError');
        return listMap(found, (f) => f.face);
      },
      // Without waiting for text that needs it: then it is there at once.
      add(face) {
        if (stateOf(mine(face)).css) throw new DOMException('a CSS-connected face', 'InvalidModificationError');
        if (fontSet.has(face)) return fonts;
        fontSet.add(face);
        const { status } = stateOf(face);
        if (status === 'unloaded') start(face);
        else if (status === 'loaded') show(face);
        else internals.fontsChanged();
        return fonts;
      },
      delete(face) {
        if (!fontSet.delete(mine(face))) return false;
        hide(face);
        internals.fontsChanged();
        return true;
      },
      clear() {
        fontSet.forEach(hide);
        fontSet.clear();
        internals.fontsChanged();
      },
      has(face) { return listIndexOf(members(), mine(face)) !== -1; },
      forEach(callback, self) { listEach(members(), (face) => apply(callback, self, [face, face, fonts])); },
      get size() { sync(); return css.length + fontSet.size; },
      entries: () => listMap(members(), (face) => [face, face]).values(),
      keys: () => members().values(),
      values: () => members().values(),
      [Symbol.iterator]: () => members().values(),
    });
    return { FontFace, FontFaceSet, FontFaceSetLoadEvent, fonts };
  });
