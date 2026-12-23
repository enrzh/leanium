
  // ===== prelude_dom.js: elements, styles, observers, custom elements =====

  expose('event', undefined);
  const later = (f) => { setTimeout(f, 0); };
  const illegal = (name, parent) => {
    const cls = { [name]: class extends (parent ?? Object) { constructor(key) { guard(key); super(); } } }[name];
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
      } else if (c === '\\') i++;
      else if (c === '(' || c === '[' || c === '{') depth++;
      else if (c === ')' || c === ']' || c === '}') {
        if (depth > 0) depth--;
        if (separator === '}' && c === '}' && depth === 0) {
          out.push(text.slice(start, i + 1));
          start = i + 1;
        }
      } else if (c === separator && depth === 0) {
        out.push(text.slice(start, i));
        start = i + 1;
      }
    }
    if (text.slice(start).trim()) out.push(text.slice(start));
    return out;
  };
  const stripComments = (text) => (text.includes('/*') ? text.replace(/\/\*[^]*?(\*\/|$)/g, '') : text);
  // name -> [value, priority]
  const parseDeclarations = (text) => {
    const map = new Map();
    for (const declaration of splitCss(stripComments(text), ';')) {
      const colon = declaration.indexOf(':');
      if (colon < 1) continue;
      let name = declaration.slice(0, colon).trim();
      if (!name.startsWith('--')) name = name.toLowerCase();
      let value = declaration.slice(colon + 1).trim();
      let priority = '';
      const important = /\s*!\s*important$/i.exec(value);
      if (important) {
        value = value.slice(0, important.index);
        priority = 'important';
      }
      if (value === '' && !name.startsWith('--')) continue;
      map.delete(name);
      map.set(name, [value, priority]);
    }
    return map;
  };
  const formatDeclarations = (map) => {
    let out = '';
    for (const [name, [value, priority]] of map) {
      out += `${out && ' '}${name}: ${value}${priority && ' !important'};`;
    }
    return out;
  };

  const cssNames = () => ('accent-color align-content align-items align-self all animation '
    + 'animation-composition animation-delay animation-direction animation-duration '
    + 'animation-fill-mode animation-iteration-count animation-name animation-play-state '
    + 'animation-timeline animation-timing-function appearance aspect-ratio backdrop-filter '
    + 'backface-visibility background background-attachment background-blend-mode background-clip '
    + 'background-color background-image background-origin background-position '
    + 'background-position-x background-position-y background-repeat background-size block-size '
    + 'border border-block border-block-color border-block-end border-block-start '
    + 'border-block-style border-block-width border-bottom border-bottom-color '
    + 'border-bottom-left-radius border-bottom-right-radius border-bottom-style '
    + 'border-bottom-width border-collapse border-color border-image border-image-outset '
    + 'border-image-repeat border-image-slice border-image-source border-image-width border-inline '
    + 'border-inline-color border-inline-end border-inline-start border-inline-style '
    + 'border-inline-width border-left border-left-color border-left-style border-left-width '
    + 'border-radius border-right border-right-color border-right-style border-right-width '
    + 'border-spacing border-style border-top border-top-color border-top-left-radius '
    + 'border-top-right-radius border-top-style border-top-width border-width bottom box-shadow '
    + 'box-sizing break-after break-before break-inside caption-side caret-color clear clip '
    + 'clip-path clip-rule color color-scheme column-count column-fill column-gap column-rule '
    + 'column-rule-color column-rule-style column-rule-width column-span column-width columns '
    + 'contain container container-name container-type content content-visibility '
    + 'counter-increment counter-reset counter-set cursor cx cy d direction display empty-cells '
    + 'fill fill-opacity fill-rule filter flex flex-basis flex-direction flex-flow flex-grow '
    + 'flex-shrink flex-wrap float font font-family font-feature-settings font-kerning '
    + 'font-optical-sizing font-size font-size-adjust font-stretch font-style font-synthesis '
    + 'font-variant font-variant-caps font-variant-ligatures font-variant-numeric '
    + 'font-variation-settings font-weight forced-color-adjust gap grid grid-area '
    + 'grid-auto-columns grid-auto-flow grid-auto-rows grid-column grid-column-end grid-column-gap '
    + 'grid-column-start grid-gap grid-row grid-row-end grid-row-gap grid-row-start grid-template '
    + 'grid-template-areas grid-template-columns grid-template-rows height hyphens '
    + 'image-orientation image-rendering inline-size inset inset-block inset-block-end '
    + 'inset-block-start inset-inline inset-inline-end inset-inline-start isolation '
    + 'justify-content justify-items justify-self left letter-spacing line-break line-height '
    + 'list-style list-style-image list-style-position list-style-type margin margin-block '
    + 'margin-block-end margin-block-start margin-bottom margin-inline margin-inline-end '
    + 'margin-inline-start margin-left margin-right margin-top mask mask-image mask-position '
    + 'mask-repeat mask-size max-block-size max-height max-inline-size max-width min-block-size '
    + 'min-height min-inline-size min-width mix-blend-mode object-fit object-position offset '
    + 'opacity order orphans outline outline-color outline-offset outline-style outline-width '
    + 'overflow overflow-anchor overflow-wrap overflow-x overflow-y overscroll-behavior '
    + 'overscroll-behavior-x overscroll-behavior-y padding padding-block padding-block-end '
    + 'padding-block-start padding-bottom padding-inline padding-inline-end padding-inline-start '
    + 'padding-left padding-right padding-top page-break-after page-break-before page-break-inside '
    + 'perspective perspective-origin place-content place-items place-self pointer-events position '
    + 'quotes r resize right rotate row-gap rx ry scale scroll-behavior scroll-margin '
    + 'scroll-margin-top scroll-padding scroll-padding-top scroll-snap-align scroll-snap-stop '
    + 'scroll-snap-type scrollbar-color scrollbar-gutter scrollbar-width shape-outside size speak '
    + 'stroke stroke-dasharray stroke-dashoffset stroke-linecap stroke-linejoin stroke-miterlimit '
    + 'stroke-opacity stroke-width tab-size table-layout text-align text-align-last text-anchor '
    + 'text-decoration text-decoration-color text-decoration-line text-decoration-style '
    + 'text-decoration-thickness text-emphasis text-indent text-justify text-orientation '
    + 'text-overflow text-rendering text-shadow text-size-adjust text-transform '
    + 'text-underline-offset text-wrap top touch-action transform transform-origin transform-style '
    + 'transition transition-behavior transition-delay transition-duration transition-property '
    + 'transition-timing-function translate unicode-bidi user-select vector-effect vertical-align '
    + 'view-transition-name visibility white-space widows width will-change word-break word-spacing '
    + 'word-wrap writing-mode x y z-index zoom -webkit-appearance -webkit-backdrop-filter '
    + '-webkit-box-orient -webkit-box-shadow -webkit-font-smoothing -webkit-line-clamp -webkit-mask '
    + '-webkit-mask-image -webkit-overflow-scrolling -webkit-tap-highlight-color '
    + '-webkit-text-fill-color -webkit-text-size-adjust -webkit-text-stroke -webkit-transform '
    + '-webkit-transition -webkit-user-select').split(' ');
  const cssNameSet = () => (cssNameSet.set ??= new Set(cssNames()));

  // The declarations of a `style` attribute, a CSS rule, or (read only) the
  // computed values of an element. Values are stored as given; what the engine
  // does not understand it skips when it styles the page.
  let CSSStyleDeclaration;
  const styleClass = () => {
    if (CSSStyleDeclaration) return CSSStyleDeclaration;
    CSSStyleDeclaration = class CSSStyleDeclaration {
      #source; #text = null; #map; #computed;
      constructor(key, source, computed = false) {
        guard(key);
        this.#source = source;
        this.#computed = computed;
      }
      #read() {
        if (this.#computed) return new Map();
        const text = this.#source.read();
        if (text !== this.#text) {
          this.#map = parseDeclarations(text);
          this.#text = text;
        }
        return this.#map;
      }
      #write(map) {
        this.#map = map;
        this.#text = formatDeclarations(map);
        this.#source.write(this.#text);
      }
      getPropertyValue(name) {
        name = `${name}`;
        if (!name.startsWith('--')) name = name.toLowerCase();
        if (this.#computed) return this.#source.value(name);
        return this.#read().get(name)?.[0] ?? '';
      }
      getPropertyPriority(name) { return this.#read().get(`${name}`.toLowerCase())?.[1] ?? ''; }
      setProperty(name, value, priority = '') {
        if (this.#computed) throw new DOMException('computed styles are read-only', 'NoModificationAllowedError');
        name = `${name}`;
        if (!name.startsWith('--')) name = name.toLowerCase();
        value = value === null ? '' : `${value}`.trim();
        if (value === '') return void this.removeProperty(name);
        if (splitCss(value, ';').length > 1 || /!\s*important$/i.test(value)) return;
        const map = this.#read();
        const old = map.get(name);
        priority = priority ? 'important' : '';
        if (old !== undefined && old[0] === value && old[1] === priority) return;
        this.#dropLonghands(map, name);
        map.set(name, [value, priority]);
        this.#write(map);
      }
      #dropLonghands(map, name) {
        map.delete(name);
        if (/^(margin|padding|border|background|font|flex|grid|overflow|transition|animation|inset|list-style|outline|text-decoration|mask|columns?)$/.test(name)) {
          for (const other of map.keys()) if (other.startsWith(name + '-')) map.delete(other);
        }
      }
      removeProperty(name) {
        name = `${name}`;
        if (!name.startsWith('--')) name = name.toLowerCase();
        const map = this.#read();
        const old = map.get(name)?.[0] ?? '';
        const size = map.size;
        this.#dropLonghands(map, name);
        if (map.size !== size) this.#write(map);
        return old;
      }
      get cssText() { return formatDeclarations(this.#read()); }
      set cssText(text) { if (!this.#computed) this.#write(parseDeclarations(`${text}`)); }
      get length() { return this.#read().size; }
      get parentRule() { return null; }
      item(i) { return [...this.#read().keys()][i] ?? ''; }
      [Symbol.iterator]() { return [...this.#read().keys()].values(); }
    };
    const proto = CSSStyleDeclaration.prototype;
    const property = (name) => ({
      get() { return this.getPropertyValue(name); },
      set(value) { this.setProperty(name, value); },
      enumerable: true,
      configurable: true,
    });
    for (const name of cssNames()) {
      const accessor = property(name);
      const camel = name.replace(/-([a-z])/g, (_, c) => c.toUpperCase());
      defineProperty(proto, name, accessor);
      if (camel !== name) defineProperty(proto, camel, accessor);
      if (name[0] === '-') defineProperty(proto, camel[0].toLowerCase() + camel.slice(1), accessor);
    }
    defineProperty(proto, 'cssFloat', property('float'));
    tag(CSSStyleDeclaration);
    return CSSStyleDeclaration;
  };
  lazy('CSSStyleDeclaration', styleClass);

  const styles = new WeakMap();
  const styleOf = (element) => {
    let style = styles.get(element);
    if (style === undefined) {
      style = new (styleClass())(only, {
        read: () => element.getAttribute('style') ?? '',
        write: (text) => native.setStyle(element, text),
      });
      styles.set(element, style);
    }
    return style;
  };
  const getComputedStyle = (element, pseudo) => {
    if (!isElement(element)) throw new TypeError("parameter 1 is not of type 'Element'");
    const read = pseudo ? () => '' : (name) => native.computed(element, name) ?? '';
    return new (styleClass())(only, { value: read }, true);
  };

  // ----- style sheets -----

  lazy('StyleSheet', () => illegal('StyleSheet'));
  lazy('CSSRule', () => {
    const cls = illegal('CSSRule');
    constants(cls, '- STYLE_RULE CHARSET_RULE IMPORT_RULE MEDIA_RULE FONT_FACE_RULE PAGE_RULE KEYFRAMES_RULE '
      + 'KEYFRAME_RULE MARGIN_RULE NAMESPACE_RULE COUNTER_STYLE_RULE SUPPORTS_RULE');
    return cls;
  });
  const ruleClasses = {
    import: 'Import', media: 'Media', 'font-face': 'FontFace', page: 'Page', keyframes: 'Keyframes',
    supports: 'Supports', container: 'Container', layer: 'LayerBlock', property: 'Property', namespace: 'Namespace',
  };
  lazy('CSSStyleSheet', () => {
    const rule = (text, sheet) => {
      text = text.trim();
      const brace = text.indexOf('{');
      const prelude = text.slice(0, brace < 0 ? undefined : brace).trim();
      const at = /^@([a-z-]+)/i.exec(prelude)?.[1].toLowerCase();
      const type = at === undefined ? 1
        : { import: 3, media: 4, 'font-face': 5, page: 6, keyframes: 7, supports: 12 }[at] ?? 0;
      const kind = at === undefined ? 'Style' : ruleClasses[at.replace(/^-[a-z]+-/, '')] ?? '';
      const r = create(the(`CSS${kind}Rule`).prototype);
      define(r, { cssText: text, type, parentStyleSheet: sheet, parentRule: null });
      const inner = brace < 0 ? '' : text.slice(brace + 1, text.lastIndexOf('}'));
      if (type === 1 || type === 5) {
        r.selectorText = prelude;
        let body = inner;
        r.style = new (styleClass())(only, { read: () => body, write: (t) => { body = t; } });
      } else if (inner) {
        r.cssRules = splitCss(stripComments(inner), '}').map((t) => rule(t, sheet));
        r.conditionText = prelude.replace(/^@[a-z-]+\s*/i, '');
        r.media = { mediaText: r.conditionText };
      }
      return r;
    };
    // Rules of a <style> live in its text, so changes here reach the page.
    class CSSStyleSheet extends the('StyleSheet') {
      #owner; #text = ''; #rules = null; #seen = null;
      disabled = false;
      constructor(key, owner) {
        super(only);
        this.#owner = key === only ? owner : null;
      }
      get ownerNode() { return this.#owner; }
      get ownerRule() { return null; }
      get parentStyleSheet() { return null; }
      get type() { return 'text/css'; }
      get href() { return this.#owner?.localName === 'link' ? this.#owner.href : null; }
      get title() { return this.#owner?.title || null; }
      get media() { return { mediaText: this.#owner?.media ?? '', length: 0 }; }
      get text() { return this.#text; }
      #source() { return this.#owner ? (this.#owner.localName === 'style' ? this.#owner.textContent : '') : this.#text; }
      get cssRules() {
        const text = this.#source();
        if (text !== this.#seen) {
          this.#seen = text;
          this.#rules = splitCss(stripComments(text), '}').map((t) => rule(t, this));
          asList('CSSRuleList', this.#rules);
        }
        return this.#rules;
      }
      get rules() { return this.cssRules; }
      #store(text) {
        if (this.#owner) native.sheetText(this.#owner, text, false);
        else this.#text = text;
        for (const style of adopters.get(this) ?? []) native.sheetText(style, text, false);
        if (sheetIds.has(this)) native.adoptSheets(null, [sheetIds.get(this)], [text]);
      }
      insertRule(text, index = 0) {
        text = `${text}`.trim();
        const rules = this.cssRules;
        if (index > rules.length) throw new DOMException('the index is out of range', 'IndexSizeError');
        if (!text.includes('{') && !text.startsWith('@')) throw new DOMException('the rule cannot be parsed', 'SyntaxError');
        if (index === rules.length && this.#owner?.localName === 'style') {
          // The usual case for CSS-in-JS: grow without rewriting.
          native.sheetText(this.#owner, `${text}\n`, true);
          rules.push(rule(text, this));
          this.#seen = this.#seen + text + '\n';
        } else {
          const texts = rules.map((r) => r.cssText);
          texts.splice(index, 0, text);
          this.#store(texts.join('\n'));
        }
        return index;
      }
      deleteRule(index) {
        const texts = this.cssRules.map((r) => r.cssText);
        if (!(index < texts.length)) throw new DOMException('the index is out of range', 'IndexSizeError');
        texts.splice(index, 1);
        this.#store(texts.join('\n'));
      }
      addRule(selector, body, index) { return this.insertRule(`${selector}{${body}}`, index ?? this.cssRules.length); }
      removeRule(index = 0) { this.deleteRule(index); }
      replaceSync(text) { this.#store(`${text}`); }
      async replace(text) { this.replaceSync(text); return this; }
    }
    tag(CSSStyleSheet);
    return CSSStyleSheet;
  });
  const sheets = new WeakMap();
  const sheetOf = (element) => {
    if (!element.isConnected) return null;
    let sheet = sheets.get(element);
    if (!sheet) sheets.set(element, (sheet = new (the('CSSStyleSheet'))(only, element)));
    return sheet;
  };
  // Adopted sheets become <style> elements at the end of the head; that is how
  // the engine gets to see them. Sheets of shadow roots stay unused.
  const adopters = new WeakMap();
  let adopted = [];
  const adopt = (list) => {
    if (list.length === adopted.length && list.every((sheet, i) => sheet === adopted[i].sheet)) return;
    for (const { style } of adopted) style.remove();
    adopted = list.map((sheet) => {
      const style = document.createElement('style');
      native.sheetText(style, sheet.text, false);
      let all = adopters.get(sheet);
      if (!all) adopters.set(sheet, (all = []));
      all.push(style);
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
    const changed = () => {
      const sheets = list.filter(Boolean);
      if (owner === document) return adopt(sheets);
      // Only told if the embedder can do anything with it.
      if (!native.stylesShadows()) return;
      const ids = sheets.map((sheet) => {
        if (!sheetIds.has(sheet)) sheetIds.set(sheet, ++lastSheet);
        return sheetIds.get(sheet);
      });
      native.adoptSheets(owner, ids, sheets.map((sheet) => sheet.text));
    };
    const proxy = new Proxy(list, {
      set(target, key, value) {
        if (target[key] !== value) {
          target[key] = value;
          changed();
        }
        return true;
      },
      deleteProperty(target, key) {
        delete target[key];
        changed();
        return true;
      },
    });
    adoptedLists.set(owner, (entry = {
      proxy,
      replace(sheets) {
        sheets = [...sheets];
        list.length = 0;
        sheets.forEach((sheet, i) => { list[i] = sheet; });
        changed();
      },
    }));
    return entry;
  };

  // ----- boxes -----

  section('DOMRectReadOnly DOMRect', () => {
    class DOMRectReadOnly {
      constructor(x = 0, y = 0, width = 0, height = 0) {
        this.x = x;
        this.y = y;
        this.width = width;
        this.height = height;
      }
      get left() { return Math.min(this.x, this.x + this.width); }
      get top() { return Math.min(this.y, this.y + this.height); }
      get right() { return Math.max(this.x, this.x + this.width); }
      get bottom() { return Math.max(this.y, this.y + this.height); }
      toJSON() {
        const { x, y, width, height, top, right, bottom, left } = this;
        return { x, y, width, height, top, right, bottom, left };
      }
      static fromRect(r) { return new this(r?.x, r?.y, r?.width, r?.height); }
    }
    class DOMRect extends DOMRectReadOnly {}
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
        this.x = x;
        this.y = y;
        this.z = z;
        this.w = w;
      }
      matrixTransform(m) { return new (the('DOMMatrix'))(m).transformPoint(this); }
      toJSON() { return { ...this }; }
      static fromPoint(p) { return new this(p?.x, p?.y, p?.z, p?.w); }
    }
    class DOMPoint extends DOMPointReadOnly {}
    tag(DOMPointReadOnly);
    tag(DOMPoint);
    return { DOMPointReadOnly, DOMPoint };
  });

  // Sixteen numbers in column order, as `matrix3d()` lists them.
  const makeMatrix = () => {
    const identity = [1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1];
    const from2d = ([a, b, c, d, e, f]) => [a, b, 0, 0, c, d, 0, 0, 0, 0, 1, 0, e, f, 0, 1];
    const times = (p, q) => identity.map((_, i) => {
      const row = i % 4;
      const column = i - row;
      return p[row] * q[column] + p[row + 4] * q[column + 1] + p[row + 8] * q[column + 2] + p[row + 12] * q[column + 3];
    });
    const parse = (text) => {
      let m = identity;
      for (const [, name, list] of `${text}`.matchAll(/\b([a-z0-9]+)\(([^()]*)\)/gi)) {
        const v = list.split(/[\s,]+/).filter(Boolean).map(parseFloat);
        if (v.some(Number.isNaN)) throw new DOMException(`cannot parse '${text}'`, 'SyntaxError');
        const step = new DOMMatrix();
        switch (name.toLowerCase()) {
          case 'matrix': case 'matrix3d': m = times(m, new DOMMatrix(v).toFloat64Array()); break;
          case 'translate': case 'translate3d': m = times(m, step.translate(...v).toFloat64Array()); break;
          case 'translatex': m = times(m, step.translate(v[0]).toFloat64Array()); break;
          case 'translatey': m = times(m, step.translate(0, v[0]).toFloat64Array()); break;
          case 'scale': m = times(m, step.scale(...v).toFloat64Array()); break;
          case 'rotate': m = times(m, step.rotate(v[0]).toFloat64Array()); break;
          default: throw new DOMException(`cannot parse '${text}'`, 'SyntaxError');
        }
      }
      return m;
    };
    const axis = { a: 0, b: 1, c: 4, d: 5, e: 12, f: 13 };
    class DOMMatrix {
      #m = identity;
      constructor(init) {
        if (typeof init === 'string') this.#m = parse(init);
        else if (init instanceof DOMMatrix) this.#m = init.#m;
        else if (init?.length === 6) this.#m = from2d(init);
        else if (init?.length === 16) this.#m = [...init];
        else if (init !== undefined && init !== null) throw new TypeError('expected 6 or 16 numbers');
      }
      static #of(m) { const r = new this(); r.#m = m; return r; }
      static get(matrix, i) { return matrix.#m[i]; }
      static put(matrix, i, v) { matrix.#m = matrix.#m.with(i, +v); }
      static fromMatrix(m) { return new this(m instanceof DOMMatrix ? m : m && [m.a, m.b, m.c, m.d, m.e, m.f]); }
      static fromFloat32Array(m) { return new this(m); }
      static fromFloat64Array(m) { return new this(m); }
      get is2D() { return [2, 3, 6, 7, 8, 9, 11, 14].every((i) => !this.#m[i]) && this.#m[10] === 1 && this.#m[15] === 1; }
      get isIdentity() { return this.#m.every((v, i) => v === identity[i]); }
      multiply(other) { return DOMMatrix.#of(times(this.#m, DOMMatrix.fromMatrix(other).#m)); }
      translate(x = 0, y = 0, z = 0) {
        return DOMMatrix.#of(times(this.#m, identity.with(12, x).with(13, y).with(14, z)));
      }
      scale(x = 1, y = x, z = 1, ox = 0, oy = 0) {
        const m = times(this.translate(ox, oy).#m, identity.with(0, x).with(5, y).with(10, z));
        return DOMMatrix.#of(m).translate(-ox, -oy);
      }
      rotate(x = 0, y, z) {
        // Only around the z axis.
        const angle = (y === undefined && z === undefined ? x : z ?? 0) * Math.PI / 180;
        const [c, s] = [Math.cos(angle), Math.sin(angle)];
        return DOMMatrix.#of(times(this.#m, from2d([c, s, -s, c, 0, 0])));
      }
      flipX() { return this.scale(-1, 1); }
      flipY() { return this.scale(1, -1); }
      inverse() {
        // Gauss-Jordan on [m | identity], by columns.
        const m = [0, 1, 2, 3].map((c) => [...this.#m.slice(4 * c, 4 * c + 4), ...identity.slice(4 * c, 4 * c + 4)]);
        for (let i = 0; i < 4; i++) {
          let best = i;
          for (let k = i + 1; k < 4; k++) if (Math.abs(m[k][i]) > Math.abs(m[best][i])) best = k;
          if (!m[best][i]) return DOMMatrix.#of(identity.map(() => NaN));
          [m[i], m[best]] = [m[best], m[i]];
          const pivot = m[i][i];
          m[i] = m[i].map((v) => v / pivot);
          for (let k = 0; k < 4; k++) {
            const factor = m[k][i];
            if (k !== i && factor) m[k] = m[k].map((v, j) => v - factor * m[i][j]);
          }
        }
        return DOMMatrix.#of(m.flatMap((c) => c.slice(4)));
      }
      transformPoint({ x = 0, y = 0, z = 0, w = 1 } = {}) {
        const m = this.#m;
        return new (the('DOMPoint'))(...[0, 1, 2, 3].map((r) => m[r] * x + m[r + 4] * y + m[r + 8] * z + m[r + 12] * w));
      }
      toFloat64Array() { return new Float64Array(this.#m); }
      toFloat32Array() { return new Float32Array(this.#m); }
      toString() {
        const m = this.#m;
        return this.is2D ? `matrix(${[0, 1, 4, 5, 12, 13].map((i) => m[i]).join(', ')})` : `matrix3d(${m.join(', ')})`;
      }
    }
    const access = (i) => ({
      get() { return get(this, i); }, set(v) { put(this, i, v); }, enumerable: true, configurable: true,
    });
    const { get, put } = DOMMatrix;
    delete DOMMatrix.get;
    delete DOMMatrix.put;
    for (const name of ['multiply', 'translate', 'scale', 'rotate']) {
      define(DOMMatrix.prototype, {
        [`${name}Self`](...args) {
          this[name](...args).toFloat64Array().forEach((v, i) => put(this, i, v));
          return this;
        },
      });
    }
    for (const name in axis) defineProperty(DOMMatrix.prototype, name, access(axis[name]));
    for (let i = 0; i < 16; i++) {
      defineProperty(DOMMatrix.prototype, `m${(i >> 2) + 1}${i % 4 + 1}`, access(i));
    }
    tag(DOMMatrix);
    return DOMMatrix;
  };
  section('DOMMatrix DOMMatrixReadOnly WebKitCSSMatrix', () => {
    const DOMMatrix = makeMatrix();
    return { DOMMatrix, DOMMatrixReadOnly: DOMMatrix, WebKitCSSMatrix: DOMMatrix };
  });

  const isViewport = (element) => element === document.documentElement
    || (element === document.body && document.compatMode === 'BackCompat');

  // ----- scrolling -----

  // What native code calls the element: null is the viewport.
  const scrolled = (element) => (isViewport(element) ? null : element);
  const clientBox = (element, field) => {
    const value = native.scrollBox(scrolled(element))?.[field];
    return value === undefined ? undefined : Math.round(value);
  };
  const behaviors = ['auto', 'instant', 'smooth'];
  const aligns = ['start', 'center', 'end', 'nearest'];
  // With `args` as of `scrollTo` and `scrollBy`.
  const scroll = (target, relative, args) => {
    if (args.length === 0) return;
    let [x, y] = args;
    let behavior;
    if (args.length === 1) {
      if (typeof x !== 'object' && x !== undefined) throw new TypeError('the options are not an object');
      ({ left: x, top: y, behavior } = x ?? {});
    }
    const now = native.scrollBox(target);
    if (now === undefined) return;
    const place = (v, at) => {
      if (v === undefined) return at;
      return (Number.isFinite(v = Number(v)) ? v : 0) + (relative ? at : 0);
    };
    native.scrollTo(target, place(x, now[0]), place(y, now[1]), behaviors.indexOf(`${behavior}`));
  };

  // ----- attributes as objects -----

  section('Attr NamedNodeMap', () => {
    class Attr {
      #element; #name; #value;
      constructor(key, element, name, value) {
        guard(key);
        this.#element = element;
        this.#name = name;
        this.#value = value;
      }
      get name() { return this.#name; }
      get nodeName() { return this.#name; }
      get localName() { return this.#name.slice(this.#name.indexOf(':') + 1); }
      get prefix() { return this.#name.includes(':') ? this.#name.split(':')[0] : null; }
      get namespaceURI() { return null; }
      get nodeType() { return 2; }
      get specified() { return true; }
      get ownerElement() { return this.#element; }
      get value() { return this.#element?.getAttribute(this.#name) ?? this.#value; }
      set value(v) {
        this.#value = `${v}`;
        this.#element?.setAttribute(this.#name, v);
      }
      get nodeValue() { return this.value; }
      set nodeValue(v) { this.value = v; }
      get textContent() { return this.value; }
      set textContent(v) { this.value = v; }
      cloneNode() { return new Attr(only, null, this.#name, this.value); }
    }
    tag(Attr);
    // A snapshot; it does not follow later changes.
    class NamedNodeMap {
      #element;
      constructor(key, element) {
        guard(key);
        this.#element = element;
        const names = element.getAttributeNames();
        names.forEach((name, i) => { this[i] = new Attr(only, element, name, ''); });
        defineProperty(this, 'length', { value: names.length });
        for (const name of names) {
          if (!(name in this)) defineProperty(this, name, { value: this.getNamedItem(name), configurable: true });
        }
      }
      item(i) { return this[i] ?? null; }
      getNamedItem(name) { return this.#element.getAttributeNode(name); }
      getNamedItemNS(ns, name) { return this.#element.getAttributeNode(name); }
      setNamedItem(attr) { return this.#element.setAttributeNode(attr); }
      setNamedItemNS(attr) { return this.#element.setAttributeNode(attr); }
      removeNamedItem(name) { return this.#element.removeAttributeNode(this.getNamedItem(name)); }
    }
    define(NamedNodeMap.prototype, { [Symbol.iterator]: A.values });
    tag(NamedNodeMap);
    return { Attr, NamedNodeMap };
  });

  // ----- data-* -----

  const UPPER = /[A-Z]/g;
  const dashed = new Map();
  let lastKey, lastName;
  const dataName = (key) => (key === lastKey ? lastName : (lastName = dashName(lastKey = key)));
  const dashName = (key) => {
    let name = dashed.get(key);
    if (name === undefined) {
      name = 'data-' + key.replace(UPPER, (c) => '-' + c.toLowerCase());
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
      return (typeof k === 'string' ? owner(t).getAttribute(dataName(k)) : null) ?? Reflect.get(t, k);
    },
    has: (t, k) => (typeof k === 'string' && owner(t).hasAttribute(dataName(k))) || Reflect.has(t, k),
    set(t, k, v) {
      if (/-[a-z]/.test(k)) throw new DOMException(`'${k}' is not a valid property name`, 'SyntaxError');
      owner(t).setAttribute(dataName(k), v);
      return true;
    },
    deleteProperty(t, k) {
      if (typeof k === 'string') owner(t).removeAttribute(dataName(k));
      return true;
    },
    ownKeys: (t) => owner(t).getAttributeNames()
      .filter((n) => n.startsWith('data-') && !/[A-Z]/.test(n))
      .map((n) => n.slice(5).replace(/-([a-z])/g, (_, c) => c.toUpperCase())),
    getOwnPropertyDescriptor(t, k) {
      const value = typeof k === 'string' ? owner(t).getAttribute(dataName(k)) : null;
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
  const datasetOf = (element) => {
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

  // ----- reflected attributes -----
  // These only define accessors, as `decorate` in prelude_html.js must.

  const accessor = (proto, name, get, set) =>
    defineProperty(proto, name, { get, set, enumerable: true, configurable: true });
  // Each word is `property` or `property=attribute`.
  const words = (list, f) => {
    for (const word of list.split(' ')) {
      const [name, attribute = name.toLowerCase()] = word.split('=');
      f(name, attribute);
    }
  };
  const reflect = {
    string: (proto, list) => words(list, (name, attribute) => accessor(proto, name,
      function get() { return this.getAttribute(attribute) ?? ''; },
      function set(v) { this.setAttribute(attribute, v); })),
    bool: (proto, list) => words(list, (name, attribute) => accessor(proto, name,
      function get() { return this.hasAttribute(attribute); },
      function set(v) { this.toggleAttribute(attribute, !!v); })),
    number: (proto, list, fallback = 0) => words(list, (name, attribute) => accessor(proto, name,
      function get() {
        const n = parseInt(this.getAttribute(attribute), 10);
        return Number.isNaN(n) ? fallback : n;
      },
      function set(v) { this.setAttribute(attribute, Math.trunc(Number(v)) || 0); })),
    url: (proto, list) => words(list, (name, attribute) => accessor(proto, name,
      function get() {
        const v = this.getAttribute(attribute);
        return v === null ? '' : native.resolve(v) ?? v;
      },
      function set(v) { this.setAttribute(attribute, v); })),
    // Null without the attribute; setting null removes it.
    nullable: (proto, list) => words(list, (name, attribute) => accessor(proto, name,
      function get() { return this.getAttribute(attribute); },
      function set(v) {
        if (v === null || v === undefined) this.removeAttribute(attribute);
        else this.setAttribute(attribute, v);
      })),
  };
  // A second kind of token list, over any attribute: `relList`, `part`.
  const tokenProperty = (proto, name, attribute, supported) => {
    const lists = new WeakMap();
    accessor(proto, name, function get() {
      let list = lists.get(this);
      if (list === undefined) {
        const element = this;
        const tokens = () => (element.getAttribute(attribute) ?? '').split(/\s+/).filter(Boolean);
        const store = (t) => element.setAttribute(attribute, [...new Set(t)].join(' '));
        list = {
          get length() { return tokens().length; },
          get value() { return element.getAttribute(attribute) ?? ''; },
          set value(v) { element.setAttribute(attribute, v); },
          item: (i) => tokens()[i] ?? null,
          contains: (t) => tokens().includes(`${t}`),
          add: (...t) => store([...tokens(), ...t]),
          remove: (...t) => store(tokens().filter((x) => !t.includes(x))),
          toggle(t, force = !this.contains(t)) {
            if (force) this.add(t);
            else this.remove(t);
            return force;
          },
          supports: (t) => supported?.includes(`${t}`.toLowerCase()) ?? false,
          forEach: (f) => tokens().forEach(f),
          toString: () => element.getAttribute(attribute) ?? '',
          [Symbol.iterator]: () => tokens().values(),
        };
        lists.set(this, list);
      }
      return list;
    }, function set(v) { this.setAttribute(attribute, v); });
  };

  // ----- nodes -----

  define(Node.prototype, {
    normalize() {
      let next;
      for (let n = this.firstChild; n; n = next) {
        next = n.nextSibling;
        if (n.nodeType !== 3) {
          n.normalize();
          continue;
        }
        while (next && next.nodeType === 3) {
          n.data += next.data;
          const after = next.nextSibling;
          next.remove();
          next = after;
        }
        if (n.data === '') n.remove();
      }
    },
    isSameNode(other) { return this === other; },
    isEqualNode(other) {
      if (this === other) return true;
      if (!other || this.nodeType !== other.nodeType || this.nodeName !== other.nodeName
        || this.nodeValue !== other.nodeValue) return false;
      if (this.nodeType === 1) {
        const names = this.getAttributeNames();
        if (names.length !== other.getAttributeNames().length
          || names.some((n) => this.getAttribute(n) !== other.getAttribute(n))) return false;
      }
      let a = this.firstChild;
      let b = other.firstChild;
      for (; a && b; a = a.nextSibling, b = b.nextSibling) if (!a.isEqualNode(b)) return false;
      return a === b;
    },
    compareDocumentPosition(other) { return native.position(this, other); },
    get baseURI() { return native.resolve('') ?? href; },
    lookupNamespaceURI() { return this.namespaceURI ?? null; },
    lookupPrefix() { return null; },
    isDefaultNamespace(ns) { return ns === (this.namespaceURI ?? null); },
  });
  for (const target of [Node, Node.prototype]) {
    for (const [name, value] of [['DISCONNECTED', 1], ['PRECEDING', 2], ['FOLLOWING', 4],
      ['CONTAINS', 8], ['CONTAINED_BY', 16], ['IMPLEMENTATION_SPECIFIC', 32]]) {
      defineProperty(target, `DOCUMENT_POSITION_${name}`, { value, enumerable: true });
    }
  }
  define(CharacterData.prototype, {
    appendData(text) { this.data += text; },
    substringData(at, count) { return this.data.substr(at, count); },
    insertData(at, text) { this.data = this.data.slice(0, at) + text + this.data.slice(at); },
    deleteData(at, count) { this.data = this.data.slice(0, at) + this.data.slice(at + count); },
    replaceData(at, count, text) { this.data = this.data.slice(0, at) + text + this.data.slice(at + count); },
  });
  define(Text.prototype, {
    splitText(at) {
      const rest = document.createTextNode(this.data.slice(at));
      this.data = this.data.slice(0, at);
      this.parentNode?.insertBefore(rest, this.nextSibling);
      return rest;
    },
    get wholeText() { return this.data; },
  });

  // Neither can come out of an HTML parser.
  for (const [name, parent] of [['CDATASection', Text], ['ProcessingInstruction', CharacterData]]) {
    lazy(name, () => illegal(name, parent));
  }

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
  const qualified = (ns, name) =>
    (ns === 'http://www.w3.org/1999/xlink' && !`${name}`.includes(':') ? `xlink:${name}` : `${name}`);

  const { matches } = Element.prototype;
  define(Element.prototype, {
    get style() { return styleOf(this); },
    set style(v) { styleOf(this).cssText = v; },
    get attributes() { return new (the('NamedNodeMap'))(only, this); },
    getAttributeNode(name) {
      return this.hasAttribute(name) ? new (the('Attr'))(only, this, `${name}`, '') : null;
    },
    setAttributeNode(attr) {
      const old = this.getAttributeNode(attr.name);
      this.setAttribute(attr.name, attr.value);
      return old;
    },
    removeAttributeNode(attr) {
      this.removeAttribute(attr.name);
      return attr;
    },
    getAttributeNS(ns, name) { return this.getAttribute(qualified(ns, name)) ?? this.getAttribute(name); },
    setAttributeNS(ns, name, value) { this.setAttribute(qualified(ns, name), value); },
    removeAttributeNS(ns, name) { this.removeAttribute(qualified(ns, name)); },
    hasAttributeNS(ns, name) { return this.hasAttribute(qualified(ns, name)) || this.hasAttribute(name); },
    getElementsByTagNameNS(ns, name) { return this.getElementsByTagName(name); },
    webkitMatchesSelector: matches,
    insertAdjacentHTML(where, html) { native.insertMarkup(this, placeOf(where), html); },
    insertAdjacentElement(where, element) { return insertAt(this, where, element); },
    insertAdjacentText(where, text) { insertAt(this, where, document.createTextNode(text)); },
    setHTMLUnsafe(html) { native.setMarkup(this, html, true); },
    getHTML(options) { return native.getHTML(this, !!options?.serializableShadowRoots, [...options?.shadowRoots ?? []]); },
    getBoundingClientRect() { return boxOf(this); },
    getClientRects() {
      const r = native.rect(this);
      return asList('DOMRectList', r === undefined ? [] : [newRect(...r)]);
    },
    get clientWidth() { return clientBox(this, 6) ?? (isViewport(this) ? innerWidth : Math.round(boxOf(this).width)); },
    get clientHeight() { return clientBox(this, 7) ?? (isViewport(this) ? innerHeight : Math.round(boxOf(this).height)); },
    get clientTop() { return clientBox(this, 5) ?? 0; },
    get clientLeft() { return clientBox(this, 4) ?? 0; },
    get scrollWidth() {
      return clientBox(this, 2) ?? Math.max(Math.round(boxOf(this).width), isViewport(this) ? innerWidth : 0);
    },
    get scrollHeight() {
      return clientBox(this, 3) ?? Math.max(Math.round(boxOf(this).height), isViewport(this) ? innerHeight : 0);
    },
    get scrollTop() { return native.scrollBox(scrolled(this))?.[1] ?? 0; },
    set scrollTop(v) { scroll(scrolled(this), false, [undefined, v]); },
    get scrollLeft() { return native.scrollBox(scrolled(this))?.[0] ?? 0; },
    set scrollLeft(v) { scroll(scrolled(this), false, [v, undefined]); },
    scroll(...args) { scroll(scrolled(this), false, args); },
    scrollTo(...args) { scroll(scrolled(this), false, args); },
    scrollBy(...args) { scroll(scrolled(this), true, args); },
    scrollIntoView(how) {
      const { block = how === false ? 'end' : 'start', inline = 'nearest', behavior } = Object(how);
      native.scrollIntoView(this, aligns.indexOf(`${block}`), aligns.indexOf(`${inline}`), behaviors.indexOf(`${behavior}`));
    },
    scrollIntoViewIfNeeded() { native.scrollIntoView(this, 3, 3, 0); },
    checkVisibility(options) {
      if (native.rect(this) === undefined) return false;
      if ((options?.visibilityProperty || options?.checkVisibilityCSS)
        && /^(hidden|collapse)$/.test(native.computed(this, 'visibility'))) return false;
      if (options?.opacityProperty || options?.checkOpacity) {
        for (let e = this; e; e = e.assignedSlot ?? e.parentElement ?? e.getRootNode().host) {
          if (Number(native.computed(e, 'opacity') ?? 1) === 0) return false;
        }
      }
      return true;
    },
    get prefix() { return null; },
    get shadowRoot() { return native.shadowRoot(this, false); },
    attachShadow(init) { return attachShadow(this, init); },
    get assignedSlot() { return native.assignedSlot(this); },
    animate() { return finishedAnimation(); },
    getAnimations() { return []; },
    async requestFullscreen() { throw new TypeError('fullscreen is not supported'); },
    requestPointerLock() {},
  });
  reflect.string(Element.prototype, 'slot');
  tokenProperty(Element.prototype, 'part', 'part');
  reflect.nullable(Element.prototype, 'role ariaLabel=aria-label ariaHidden=aria-hidden '
    + 'ariaExpanded=aria-expanded ariaSelected=aria-selected ariaChecked=aria-checked '
    + 'ariaDisabled=aria-disabled ariaCurrent=aria-current ariaPressed=aria-pressed '
    + 'ariaLive=aria-live ariaModal=aria-modal ariaBusy=aria-busy ariaHasPopup=aria-haspopup '
    + 'ariaLevel=aria-level ariaValueNow=aria-valuenow ariaValueMin=aria-valuemin '
    + 'ariaValueMax=aria-valuemax ariaValueText=aria-valuetext ariaDescription=aria-description');

  // Animations jump to their end: the page is shown at rest.
  const finishedAnimation = () => {
    const animation = as('Animation', new EventTarget());
    define(animation, {
      playState: 'finished', currentTime: 0, playbackRate: 1, effect: null, pending: false,
      onfinish: null, oncancel: null,
      play() {}, pause() {}, cancel() {}, reverse() {}, commitStyles() {}, persist() {},
      updatePlaybackRate() {}, finish() {},
    });
    animation.finished = animation.ready = Promise.resolve(animation);
    later(() => {
      const event = new Event('finish');
      animation.onfinish?.(event);
      dispatch(animation, event, true);
    });
    return animation;
  };

  const focusEvents = (target, names, relatedTarget) => {
    for (const name of names) {
      const bubbles = name.startsWith('focus') && name !== 'focus';
      dispatch(target, new (the('FocusEvent'))(name, { bubbles, composed: true, relatedTarget }), true);
    }
  };
  const focusable = (e) => e.hasAttribute('tabindex') || e.isContentEditable
    || (/^(input|button|select|textarea)$/.test(e.localName) && !e.disabled)
    || (/^(a|area)$/.test(e.localName) && e.hasAttribute('href'))
    || /^(iframe|summary)$/.test(e.localName);
  // The element with the focus is known to `events.rs`, as the browser wants to
  // know too. A listener may move it elsewhere in the middle.
  const moveFocus = (to) => {
    const old = native.focused(0);
    if (old === to) return;
    native.focused(0, null);
    if (old !== null) {
      focusEvents(old, ['blur', 'focusout'], to);
      if (native.focused(0) !== null || (to !== null && !to.isConnected)) return;
    }
    if (to === null) return;
    native.focused(0, to);
    focusEvents(to, ['focus', 'focusin'], old);
  };
  const focusMembers = {
    focus() {
      const root = native.shadowRoot(this, true);
      if (root?.delegatesFocus) {
        // Not if the focus is in there already.
        if (!root.activeElement) [...root.querySelectorAll('*')].find(focusable)?.focus();
        return;
      }
      if (this.isConnected && focusable(this)) moveFocus(this);
    },
    blur() { if (native.focused(0) === this) moveFocus(null); },
    get dataset() { return datasetOf(this); },
    get tabIndex() {
      const n = parseInt(this.getAttribute('tabindex'), 10);
      return Number.isNaN(n) ? (focusable(this) ? 0 : -1) : n;
    },
    set tabIndex(v) { this.setAttribute('tabindex', v | 0); },
    get nonce() { return native.nonce(this) ?? ''; },
    set nonce(v) { native.nonce(this, `${v}`); },
  };
  define(HTMLElement.prototype, focusMembers);
  define(SVGElement.prototype, focusMembers);
  section('SVGAnimatedString', () => {
    class SVGAnimatedString {
      #element; #name;
      constructor(key, element, name) {
        guard(key);
        this.#element = element;
        this.#name = name;
      }
      get baseVal() { return this.#element.getAttribute(this.#name) ?? ''; }
      set baseVal(v) { this.#element.setAttribute(this.#name, v); }
      get animVal() { return this.baseVal; }
    }
    tag(SVGAnimatedString);
    return { SVGAnimatedString };
  });
  define(SVGElement.prototype, {
    get className() { return new (the('SVGAnimatedString'))(only, this, 'class'); },
    get href() {
      return new (the('SVGAnimatedString'))(only, this, this.hasAttribute('href') ? 'href' : 'xlink:href');
    },
    get ownerSVGElement() { return this.parentElement?.closest('svg') ?? null; },
    get viewportElement() { return this.ownerSVGElement; },
    get style() { return styleOf(this); },
    set style(v) { styleOf(this).cssText = v; },
  });

  reflect.string(HTMLElement.prototype, 'title lang dir accessKey');
  define(HTMLElement.prototype, {
    get hidden() { return this.hasAttribute('hidden'); },
    set hidden(v) { this.toggleAttribute('hidden', !!v); },
    get inert() { return this.hasAttribute('inert'); },
    set inert(v) { this.toggleAttribute('inert', !!v); },
    get draggable() { return this.getAttribute('draggable') === 'true'; },
    set draggable(v) { this.setAttribute('draggable', !!v); },
    get spellcheck() { return this.getAttribute('spellcheck') !== 'false'; },
    set spellcheck(v) { this.setAttribute('spellcheck', !!v); },
    get translate() { return this.getAttribute('translate') !== 'no'; },
    set translate(v) { this.setAttribute('translate', v ? 'yes' : 'no'); },
    get contentEditable() { return this.getAttribute('contenteditable') ?? 'inherit'; },
    set contentEditable(v) { this.setAttribute('contenteditable', v); },
    get isContentEditable() {
      const v = this.closest('[contenteditable]')?.getAttribute('contenteditable');
      return v !== undefined && v !== 'false';
    },
    get popover() { return this.getAttribute('popover'); },
    set popover(v) { if (v === null) this.removeAttribute('popover'); else this.setAttribute('popover', v); },
    get innerText() { return this.textContent; },
    set innerText(text) {
      this.textContent = '';
      `${text}`.split(/\r\n|\r|\n/).forEach((line, i) => {
        if (i) this.appendChild(document.createElement('br'));
        if (line) this.appendChild(document.createTextNode(line));
      });
    },
    get outerText() { return this.textContent; },
    set outerText(text) { this.replaceWith(document.createTextNode(text)); },
    get offsetWidth() { return Math.round(boxOf(this).width); },
    get offsetHeight() { return Math.round(boxOf(this).height); },
    get offsetTop() { return Math.round(boxOf(this).top); },
    get offsetLeft() { return Math.round(boxOf(this).left); },
    get offsetParent() {
      return this === document.body || native.rect(this) === undefined ? null : document.body;
    },
    click() {
      if (this.disabled) return;
      const type = this.localName === 'input' ? this.type : '';
      const old = this.checked;
      if (type === 'checkbox') this.checked = !old;
      if (type === 'radio') this.checked = true;
      const event = new (the('PointerEvent'))('click', { bubbles: true, cancelable: true, composed: true });
      const kept = dispatch(this, event, false);
      if (type === 'checkbox' || type === 'radio') {
        if (!kept) this.checked = old;
        else if (this.checked !== old) {
          dispatch(this, new Event('input', { bubbles: true, composed: true }), true);
          dispatch(this, new Event('change', { bubbles: true }), true);
        }
      }
    },
    attachInternals() {
      const definition = definitions.get(this.localName);
      if (!definition || definition.disabled.has('internals') || internalsOf.has(this)) {
        throw new DOMException('the element cannot have internals, or has them already', 'NotSupportedError');
      }
      return new (the('ElementInternals'))(only, this);
    },
  });

  const internalsOf = new WeakMap();
  // Names of the custom elements that take part in forms.
  const formNames = [];
  const formOwner = (element) => {
    const id = element.getAttribute('form');
    return id ? element.getRootNode().getElementById?.(id) ?? null : element.closest('form');
  };
  section('ElementInternals', () => {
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
      states = new Set();
      #inForm() {
        if (definitions.get(this.#element.localName)?.formAssociated) return this.#element;
        throw new DOMException('the element is not form-associated', 'NotSupportedError');
      }
      get shadowRoot() { return native.shadowRoot(this.#element, true); }
      get form() { return formOwner(this.#inForm()); }
      get labels() {
        const { id } = this.#inForm();
        const root = this.#element.getRootNode();
        const byId = id && root.querySelectorAll ? [...root.querySelectorAll(`label[for="${CSS.escape(id)}"]`)] : [];
        const around = this.#element.closest('label');
        return asList('NodeList', around && !byId.includes(around) ? [around, ...byId] : byId);
      }
      get willValidate() { return !this.#inForm().hasAttribute('disabled'); }
      get validity() {
        this.#inForm();
        const flags = this.#flags;
        const state = {};
        for (const name of ['valueMissing', 'typeMismatch', 'patternMismatch', 'tooLong', 'tooShort',
          'rangeUnderflow', 'rangeOverflow', 'stepMismatch', 'badInput', 'customError']) state[name] = !!flags[name];
        state.valid = !Object.values(state).includes(true);
        return as('ValidityState', state);
      }
      get validationMessage() { this.#inForm(); return this.#message; }
      setFormValue(value) {
        this.#inForm();
        this.#value = value ?? null;
      }
      setValidity(flags = {}, message = '') {
        this.#inForm();
        const bad = Object.values(flags).some(Boolean);
        if (bad && !message) throw new TypeError('a message is required for a flag that is set');
        this.#flags = { ...flags };
        this.#message = bad ? `${message}` : '';
      }
      checkValidity() {
        if (this.validity.valid) return true;
        dispatch(this.#element, new Event('invalid', { cancelable: true }), true);
        return false;
      }
      reportValidity() { return this.checkValidity(); }
    }
    tag(ElementInternals);
    return { ElementInternals };
  });

  define(Text.prototype, { get assignedSlot() { return native.assignedSlot(this); } });
  define(ShadowRoot.prototype, {
    get host() { return native.rootInfo(this)[0]; },
    get mode() { return native.rootInfo(this)[1] ? 'closed' : 'open'; },
    get delegatesFocus() { return native.rootInfo(this)[2]; },
    get slotAssignment() { return native.rootInfo(this)[3] ? 'manual' : 'named'; },
    get clonable() { return native.rootInfo(this)[4]; },
    get serializable() { return native.rootInfo(this)[5]; },
    get innerHTML() { return native.getHTML(this, false, []); },
    set innerHTML(html) { native.setMarkup(this, html); },
    setHTMLUnsafe(html) { native.setMarkup(this, html, true); },
    getHTML(options) { return native.getHTML(this, !!options?.serializableShadowRoots, [...options?.shadowRoots ?? []]); },
    get activeElement() {
      const active = native.focused(0);
      if (active === null) return null;
      const seen = native.retarget(active, this);
      return seen.getRootNode() === this ? seen : null;
    },
    get styleSheets() {
      const all = [...this.querySelectorAll('style, link[rel~="stylesheet" i]')].map(sheetOf).filter(Boolean);
      return asList('StyleSheetList', all);
    },
    get adoptedStyleSheets() { return adoptedBy(this).proxy; },
    set adoptedStyleSheets(v) { adoptedBy(this).replace(v); },
    get fullscreenElement() { return null; },
    get pointerLockElement() { return null; },
    elementFromPoint() { return null; },
    elementsFromPoint() { return []; },
    getSelection() { return null; },
    getAnimations() { return []; },
  });
  defineHandlers([ShadowRoot.prototype], ['slotchange']);
  let shadowNoted = false;
  const attachShadow = (host, init) => {
    const mode = `${init?.mode}`;
    if (mode !== 'open' && mode !== 'closed') throw new TypeError(`'${mode}' is not a mode of a shadow root`);
    if (definitions.get(host.localName)?.disabled.has('shadow')) {
      throw new DOMException('the element does without a shadow root', 'NotSupportedError');
    }
    const root = native.attachShadow(host, mode === 'closed', !!init.delegatesFocus,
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
    for (const host of native.shadowHosts()) {
      const visible = new Set();
      for (const slot of native.shadowRoot(host, true).querySelectorAll('slot')) {
        if (!slot.closest('[hidden]')) visible.add(slot.getAttribute('name') ?? '');
      }
      for (const child of [...host.childNodes]) {
        if (child instanceof Element) {
          if (visible.has(child.getAttribute('slot') ?? '')) continue;
          native.setStyle(child, `${child.getAttribute('style') ?? ''};display:none !important`);
        } else if (child instanceof Text && !visible.has('')) {
          child.data = '';
        }
      }
    }
  };

  // ----- observers -----

  const callbackArg = (callback) => {
    if (typeof callback !== 'function') throw new TypeError("parameter 1 is not of type 'Function'");
    return callback;
  };
  section('MutationRecord MutationObserver WebKitMutationObserver', () => {
    const mutationObservers = new Map();
    let lastObserver = 0;
    const mutationKinds = ['childList', 'attributes', 'characterData'];
    class MutationRecord {
      constructor(key, [kind, target, added, removed, previous, next, name, old]) {
        guard(key);
        this.type = mutationKinds[kind];
        this.target = target;
        this.addedNodes = added ?? [];
        this.removedNodes = removed ?? [];
        this.previousSibling = previous;
        this.nextSibling = next;
        this.attributeName = name;
        this.attributeNamespace = null;
        this.oldValue = old;
      }
    }
    tag(MutationRecord);
    const recordsOf = (id) => native.records(id).map((r) => {
      const record = new MutationRecord(only, r);
      for (const list of [record.addedNodes, record.removedNodes]) {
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
        const filter = options.attributeFilter;
        const attributes = options.attributes ?? (filter !== undefined || options.attributeOldValue !== undefined);
        const data = options.characterData ?? options.characterDataOldValue !== undefined;
        if (!options.childList && !attributes && !data) {
          throw new TypeError("The options object must set at least one of 'attributes', 'characterData', or 'childList' to true.");
        }
        const bits = (options.childList ? 1 : 0) | (attributes ? 2 : 0) | (data ? 4 : 0)
          | (options.subtree ? 8 : 0) | (options.attributeOldValue ? 16 : 0)
          | (options.characterDataOldValue ? 32 : 0);
        native.observe(this.#id, target, bits, filter && [...filter].map(String));
        mutationObservers.set(this.#id, { observer: this, callback: this.#callback });
      }
      disconnect() {
        native.disconnect(this.#id);
        mutationObservers.delete(this.#id);
        for (const o of helpersOf(this)) o.disconnect();
      }
      takeRecords() { return [...recordsOf(this.#id), ...helpersOf(this).flatMap((o) => o.takeRecords())]; }
    }
    tag(MutationObserver);
    internals.deliver = () => {
      for (const id of native.waiting()) {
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
        for (const old of watchers.keys()) if (!native.watches(old)) watchers.delete(old);
        sweepWatchers = Math.max(64, watchers.size * 2);
      }
      watchers.set(id, receive);
    };
    const unwatch = (id, target) => {
      native.unwatch(id, target);
      if (!native.watches(id)) watchers.delete(id);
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
          if (waiting.push(target) === 1) later(deliver);
        },
        remove(target) {
          if (target) targets.delete(target);
          else targets.clear();
        },
        take() {
          const list = waiting.filter((t) => targets.has(t)).map(make);
          waiting = [];
          return list;
        },
      };
    };
    const needElement = (target) => {
      if (!isElement(target)) throw new TypeError("parameter 1 is not of type 'Element'");
    };
    const parseMargin = (text) => {
      const sides = `${text ?? '0px'}`.trim().split(/\s+/).map((side) => {
        const m = side === '' ? [0, 0, 'px'] : /^([+-]?(?:\d+\.?\d*|\.\d+))(px|%)$/i.exec(side);
        if (m === null) throw new DOMException('a margin must be given in pixels or percent', 'SyntaxError');
        return [Number(m[1]), m[2].toLowerCase()];
      });
      if (sides.length > 4) throw new DOMException('a margin has at most four sides', 'SyntaxError');
      const [top, right = top, bottom = top, left = right] = sides;
      return [top, right, bottom, left];
    };
    const showMargin = (sides) => sides.map((side) => side.join('')).join(' ');
    class IntersectionObserverEntry {
      constructor(key, target, time, isIntersecting, ratio, bounds, part, root) {
        guard(key);
        this.target = target;
        this.time = time;
        this.isIntersecting = isIntersecting;
        this.isVisible = false;
        this.intersectionRatio = ratio;
        this.boundingClientRect = bounds;
        this.intersectionRect = part;
        this.rootBounds = root;
      }
    }
    // Pages look for these on the prototype to see whether they are supported.
    define(IntersectionObserverEntry.prototype, { isIntersecting: false, intersectionRatio: 0 });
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
        if (!list.every(Number.isFinite)) throw new TypeError('a threshold is not a finite number');
        if (!list.every((t) => t >= 0 && t <= 1)) throw new RangeError('a threshold must be between 0 and 1');
        this.#thresholds = Object.freeze(list.length ? list.sort((a, b) => a - b) : [0]);
      }
      observe(target) {
        needElement(target);
        if (!(target instanceof Element) && observeElsewhere(this, 'IntersectionObserver', this.#callback, target, {
          rootMargin: this.rootMargin, scrollMargin: this.scrollMargin, threshold: this.#thresholds,
        })) return;
        const margins = [...this.#margin, ...this.#scrollMargin].flatMap(([value, unit]) => [value, unit === '%' ? 1 : 0]);
        if (native.watchSight(this.#id, target, this.#root, margins, this.#thresholds)) {
          watching(this.#id, (list) => {
            for (const [node, time, on, ratio, ...r] of list) {
              const record = new IntersectionObserverEntry(only, node, time, on !== 0, ratio,
                new DOMRectReadOnly(r[0], r[1], r[2], r[3]), new DOMRectReadOnly(r[4], r[5], r[6], r[7]),
                new DOMRectReadOnly(r[8], r[9], r[10], r[11]));
              if (this.#records.push(record) === 1) native.task(() => this.#deliver());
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
        if (!(target instanceof Element)) return helpersOf(this).forEach((o) => o.unobserve(target));
        this.#once?.remove(target);
        unwatch(this.#id, target);
      }
      disconnect() {
        this.#once?.remove();
        this.#records = [];
        for (const o of helpersOf(this)) o.disconnect();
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
    const resizeEntry = (target, [left, top, width, height], border, vertical) => {
      const size = (w, h) => Object.freeze([as('ResizeObserverSize',
        vertical ? { inlineSize: h, blockSize: w } : { inlineSize: w, blockSize: h })]);
      return as('ResizeObserverEntry', {
        target, contentRect: new DOMRectReadOnly(left, top, width, height),
        borderBoxSize: Object.freeze([as('ResizeObserverSize', { inlineSize: border[0], blockSize: border[1] })]),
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
        if (native.watchSize(this.#id, target, box)) {
          watching(this.#id, (list) => this.#deliver(list.map(([node, x, y, w, h, inline, block, vertical]) =>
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
        if (!(target instanceof Element)) return helpersOf(this).forEach((o) => o.unobserve(target));
        this.#once?.remove(target);
        unwatch(this.#id, target);
      }
      disconnect() {
        this.#once?.remove();
        unwatch(this.#id);
        for (const o of helpersOf(this)) o.disconnect();
      }
    }
    tag(ResizeObserver);
    return { IntersectionObserverEntry, IntersectionObserver, ResizeObserver };
  });
  section('PerformanceObserver', () => {
    let entryTypes;
    const supported = () => entryTypes ??= Object.freeze(native.reportsPerformance()
      ? ['largest-contentful-paint', 'mark', 'measure', 'navigation', 'paint', 'resource'] : ['mark', 'measure']);
    class PerformanceObserver {
      #callback; #types = new Set(); #records = [];
      constructor(callback) { this.#callback = callbackArg(callback); }
      static #observers = new Set();
      static #seen(entry) {
        for (const o of PerformanceObserver.#observers) o.#take(entry);
      }
      #take(entry) {
        if (this.#types.has(entry.entryType) && this.#records.push(entry) === 1) later(() => this.#deliver());
      }
      #deliver() {
        const records = this.takeRecords().sort((a, b) => a.startTime - b.startTime);
        if (records.length === 0) return;
        const list = as('PerformanceObserverEntryList', {
          getEntries: () => [...records],
          getEntriesByName: (name, type) => records.filter((e) => e.name === name && (type === undefined || e.entryType === type)),
          getEntriesByType: (type) => records.filter((e) => e.entryType === type),
        });
        apply(this.#callback, this, [list, this]);
      }
      observe(options) {
        const types = options?.entryTypes ?? (options?.type === undefined ? null : [options.type]);
        if (types === null) throw new TypeError('either `entryTypes` or `type` is needed');
        if (options.entryTypes) this.#types.clear();
        for (const type of types) {
          if (!PerformanceObserver.supportedEntryTypes.includes(type)) continue;
          this.#types.add(type);
          if (options.buffered) for (const entry of the('performance').getEntriesByType(type)) this.#take(entry);
        }
        internals.measured = PerformanceObserver.#seen;
        if (this.#types.size) PerformanceObserver.#observers.add(this);
      }
      disconnect() {
        PerformanceObserver.#observers.delete(this);
        this.#types.clear();
        this.#records = [];
      }
      takeRecords() { return this.#records.splice(0); }
      static get supportedEntryTypes() { return supported(); }
    }
    tag(PerformanceObserver);
    return { PerformanceObserver };
  });

  // ----- custom elements -----

  const definitions = new Map();
  const byConstructor = new Map();
  const upgraded = new WeakMap(); // element -> definition, or null if it failed
  const constructing = []; // elements being upgraded
  const defined = new Map(); // whenDefined promises
  const nativeCreate = Document.prototype.createElement;

  const attributeChanged = (element, definition, name, old, value) => {
    if (definition.observed.has(name) && definition.attributeChanged) {
      apply(definition.attributeChanged, element, [name, old, value, null]);
    }
  };
  const guarded = (f) => {
    try {
      f();
    } catch (e) {
      native.report(e);
    }
  };
  const upgrade = (element, definition) => {
    upgraded.set(element, null);
    setPrototypeOf(element, definition.prototype);
    constructing.push(element);
    try {
      new definition.constructor();
    } catch (e) {
      native.report(e);
      return;
    } finally {
      constructing.pop();
    }
    upgraded.set(element, definition);
    for (const name of element.getAttributeNames()) {
      guarded(() => attributeChanged(element, definition, name, null, element.getAttribute(name)));
    }
  };
  // Called by native code: 0 connected, 1 disconnected, 2 attribute, 3 made as
  // a copy.
  const reactions = (element, kind, name, old) => {
    const definition = definitions.get(element.localName);
    if (definition === undefined) {
      if (kind === 2 && element.localName === 'canvas') canvasParts?.resized(element);
      return;
    }
    let state = upgraded.get(element);
    if (state === undefined) {
      if (kind === 1 || kind === 2) return;
      upgrade(element, definition);
      state = upgraded.get(element);
      if (kind === 0 && !element.isConnected) return;
    }
    if (!state) return;
    if (kind === 2) {
      attributeChanged(element, state, name, old, element.getAttribute(name));
      if (name === 'disabled' && state.formAssociated && (old === null) === element.hasAttribute(name)) {
        apply(state.formDisabled ?? Object, element, [old === null]);
      }
      return;
    }
    if (kind === 3) return;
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
  const construct = (newTarget) => {
    const definition = byConstructor.get(newTarget);
    if (definition === undefined) throw new TypeError('Illegal constructor');
    const waiting = constructing[constructing.length - 1];
    if (waiting !== undefined && definitions.get(waiting.localName) === definition) {
      constructing[constructing.length - 1] = undefined;
      return waiting;
    }
    const element = apply(nativeCreate, document, [definition.name]);
    setPrototypeOf(element, newTarget.prototype);
    upgraded.set(element, definition);
    return element;
  };
  // Upgrades what is in and below a node, or only the elements with one name.
  const upgradeTree = (root, name) => {
    if (definitions.size === 0) return;
    for (const element of native.customElements(root, name)) {
      const definition = definitions.get(element.localName);
      if (definition && !upgraded.has(element)) {
        upgrade(element, definition);
        if (element.isConnected && upgraded.get(element)) guarded(() => reactions(element, 0));
      }
    }
  };
  section('CustomElementRegistry', () => {
    const validName = /^(?!(?:annotation-xml|color-profile|font-face(?:-(?:src|uri|format|name))?|missing-glyph)$)[a-z][^A-Z\s/>]*-[^A-Z\s/>]*$/;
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
        if (options?.extends) {
          native.log(3, `customized built-in elements are not supported: ${name}`);
          return;
        }
        const { prototype } = constructor;
        if (typeof prototype !== 'object' || prototype === null) throw new TypeError('the constructor has no prototype');
        const callback = (key) => {
          const f = prototype[`${key}Callback`];
          if (f !== undefined && typeof f !== 'function') throw new TypeError(`${key}Callback is not a function`);
          return f;
        };
        const definition = {
          name, constructor, prototype,
          connected: callback('connected'),
          disconnected: callback('disconnected'),
          adopted: callback('adopted'),
          attributeChanged: callback('attributeChanged'),
          observed: new Set(),
          disabled: new Set([...constructor.disabledFeatures ?? []].map(String)),
          formAssociated: constructor.formAssociated ? Object : undefined,
        };
        if (definition.attributeChanged) {
          definition.observed = new Set([...constructor.observedAttributes ?? []].map(String));
        }
        if (definition.formAssociated) {
          definition.formAssociated = callback('formAssociated') ?? Object;
          definition.formDisabled = callback('formDisabled');
          definition.formReset = callback('formReset');
          formNames.push(name);
        }
        if (definitions.has(name)) throw new DOMException(`"${name}" was defined meanwhile`, 'NotSupportedError');
        if (definitions.size === 0) {
          define(Document.prototype, {
            createElement(tagName, options) {
              const definition = definitions.get(tagName) ?? definitions.get(`${tagName}`.toLowerCase());
              if (definition === undefined) return apply(nativeCreate, this, [tagName, options]);
              try {
                return new definition.constructor();
              } catch (e) {
                native.report(e);
                const element = apply(nativeCreate, this, [tagName]);
                upgraded.set(element, null);
                return element;
              }
            },
          });
        }
        definitions.set(name, definition);
        byConstructor.set(constructor, definition);
        native.defineElement(name);
        upgradeTree(document, name);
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

  // ----- walking the tree -----

  section('NodeFilter TreeWalker NodeIterator', () => {
    const NodeFilter = {
      FILTER_ACCEPT: 1, FILTER_REJECT: 2, FILTER_SKIP: 3, SHOW_ALL: 0xffffffff, SHOW_ELEMENT: 1,
      SHOW_ATTRIBUTE: 2, SHOW_TEXT: 4, SHOW_CDATA_SECTION: 8, SHOW_PROCESSING_INSTRUCTION: 64,
      SHOW_COMMENT: 128, SHOW_DOCUMENT: 256, SHOW_DOCUMENT_TYPE: 512, SHOW_DOCUMENT_FRAGMENT: 1024,
    };
    const judge = (walker, node) => {
      if (!((walker.whatToShow >>> (node.nodeType - 1)) & 1)) return 3;
      const f = walker.filter;
      if (!f) return 1;
      return Number(typeof f === 'function' ? f(node) : f.acceptNode(node));
    };
    class TreeWalker {
      #root;
      constructor(key, root, whatToShow, filter) {
        guard(key);
        this.#root = root;
        this.whatToShow = whatToShow;
        this.filter = filter;
        this.currentNode = root;
      }
      get root() { return this.#root; }
      nextNode() {
        let node = this.currentNode;
        let result = 1;
        for (;;) {
          let next = result === 2 ? null : node.firstChild;
          while (!next) {
            if (node === this.#root) return null;
            next = node.nextSibling;
            if (!next) {
              node = node.parentNode;
              if (!node) return null;
            }
          }
          node = next;
          result = judge(this, node);
          if (result === 1) return (this.currentNode = node);
        }
      }
      previousNode() {
        let node = this.currentNode;
        while (node !== this.#root) {
          let previous = node.previousSibling;
          while (previous) {
            node = previous;
            const result = judge(this, node);
            if (result !== 2 && node.lastChild) {
              previous = node.lastChild;
              continue;
            }
            if (result === 1) return (this.currentNode = node);
            previous = node.previousSibling;
          }
          node = node.parentNode;
          if (!node) return null;
          if (judge(this, node) === 1) return (this.currentNode = node);
        }
        return null;
      }
      parentNode() {
        let node = this.currentNode;
        while (node && node !== this.#root) {
          node = node.parentNode;
          if (node && judge(this, node) === 1) return (this.currentNode = node);
        }
        return null;
      }
      #child(first, step) {
        const visit = (node) => {
          for (; node; node = node[step]) {
            const result = judge(this, node);
            if (result === 1) return node;
            if (result === 3) {
              const inner = visit(node[first]);
              if (inner) return inner;
            }
          }
          return null;
        };
        const node = visit(this.currentNode[first]);
        if (node) this.currentNode = node;
        return node;
      }
      firstChild() { return this.#child('firstChild', 'nextSibling'); }
      lastChild() { return this.#child('lastChild', 'previousSibling'); }
      #sibling(step) {
        let node = this.currentNode;
        if (node === this.#root) return null;
        while ((node = node[step])) if (judge(this, node) === 1) return (this.currentNode = node);
        return null;
      }
      nextSibling() { return this.#sibling('nextSibling'); }
      previousSibling() { return this.#sibling('previousSibling'); }
    }
    tag(TreeWalker);
    class NodeIterator {
      #walker; #started = false;
      constructor(key, root, whatToShow, filter) {
        guard(key);
        this.#walker = new TreeWalker(only, root, whatToShow, filter);
      }
      get root() { return this.#walker.root; }
      get referenceNode() { return this.#walker.currentNode; }
      nextNode() {
        if (!this.#started) {
          this.#started = true;
          if (judge(this.#walker, this.root) === 1) return this.root;
        }
        return this.#walker.nextNode();
      }
      previousNode() { return this.#walker.previousNode(); }
      detach() {}
    }
    tag(NodeIterator);
    return { NodeFilter, TreeWalker, NodeIterator };
  });

  // ----- ranges and selections -----

  section('Range Selection', () => {
    const lengthOf = (node) => (node instanceof CharacterData ? node.length : node.childNodes.length);
    const indexOf = (node) => {
      let i = 0;
      while ((node = node.previousSibling)) i++;
      return i;
    };
    // Boundary points are not adjusted when the tree changes under them.
    class Range {
      #start = [document, 0]; #end = [document, 0];
      get startContainer() { return this.#start[0]; }
      get startOffset() { return this.#start[1]; }
      get endContainer() { return this.#end[0]; }
      get endOffset() { return this.#end[1]; }
      get collapsed() { return this.#start[0] === this.#end[0] && this.#start[1] === this.#end[1]; }
      get commonAncestorContainer() {
        let node = this.#start[0];
        while (node && !node.contains(this.#end[0])) node = node.parentNode;
        return node;
      }
      #fix() { if (Range.#compare(this.#start, this.#end) > 0) return true; return false; }
      static #compare([a, i], [b, j]) {
        if (a === b) return Math.sign(i - j);
        const position = native.position(a, b);
        if (position & 16) { // b is inside a
          let child = b;
          while (child.parentNode !== a) child = child.parentNode;
          return indexOf(child) < i ? 1 : -1;
        }
        if (position & 8) {
          let child = a;
          while (child.parentNode !== b) child = child.parentNode;
          return indexOf(child) < j ? -1 : 1;
        }
        return position & 4 ? -1 : 1;
      }
      setStart(node, offset) { this.#start = [node, offset]; if (this.#fix()) this.#end = this.#start; }
      setEnd(node, offset) { this.#end = [node, offset]; if (this.#fix()) this.#start = this.#end; }
      setStartBefore(node) { this.setStart(node.parentNode, indexOf(node)); }
      setStartAfter(node) { this.setStart(node.parentNode, indexOf(node) + 1); }
      setEndBefore(node) { this.setEnd(node.parentNode, indexOf(node)); }
      setEndAfter(node) { this.setEnd(node.parentNode, indexOf(node) + 1); }
      selectNode(node) { this.setStartBefore(node); this.setEndAfter(node); }
      selectNodeContents(node) { this.#start = [node, 0]; this.#end = [node, lengthOf(node)]; }
      collapse(toStart = false) { if (toStart) this.#end = this.#start; else this.#start = this.#end; }
      cloneRange() {
        const r = new Range();
        r.#start = this.#start;
        r.#end = this.#end;
        return r;
      }
      compareBoundaryPoints(how, other) {
        return Range.#compare(how === 0 || how === 3 ? this.#start : this.#end,
          how === 0 || how === 1 ? other.#start : other.#end);
      }
      #take(remove) {
        const out = document.createDocumentFragment();
        const [a, i] = this.#start;
        const [b, j] = this.#end;
        const visit = (node, into) => {
          const from = [node, 0];
          const to = [node, lengthOf(node)];
          if (Range.#compare(to, this.#start) <= 0 && node !== a) return;
          if (Range.#compare(from, this.#end) >= 0 && node !== b) return;
          const whole = Range.#compare(from, this.#start) >= 0 && Range.#compare(to, this.#end) <= 0;
          if (node instanceof CharacterData) {
            const s = node === a ? i : 0;
            const e = node === b ? j : node.length;
            const copy = node.cloneNode();
            copy.data = node.data.slice(s, e);
            into.appendChild(copy);
            if (remove) if (whole && node !== a && node !== b) node.remove(); else node.deleteData(s, e - s);
          } else if (whole && node !== a && node !== b) into.appendChild(remove ? node : node.cloneNode(true));
          else {
            const copy = node.cloneNode(false);
            into.appendChild(copy);
            for (const child of [...node.childNodes]) visit(child, copy);
          }
        };
        const root = this.commonAncestorContainer;
        if (root instanceof CharacterData) visit(root, out);
        else {
          const list = [...root.childNodes];
          list.forEach((child, k) => {
            if ((root === a && k < i) || (root === b && k >= j)) return;
            visit(child, out);
          });
        }
        if (remove) this.collapse(true);
        return out;
      }
      cloneContents() { return this.#take(false); }
      extractContents() { return this.#take(true); }
      deleteContents() { this.#take(true); }
      insertNode(node) {
        let [parent, offset] = this.#start;
        if (parent instanceof CharacterData) {
          const rest = parent.splitText(offset);
          rest.parentNode.insertBefore(node, rest);
        } else parent.insertBefore(node, parent.childNodes[offset] ?? null);
      }
      surroundContents(parent) {
        parent.appendChild(this.extractContents());
        this.insertNode(parent);
      }
      createContextualFragment(html) {
        const c = this.#start[0];
        return native.fragment(html, c instanceof Element ? c : c.parentElement ?? document);
      }
      getBoundingClientRect() {
        const c = this.commonAncestorContainer;
        const e = c instanceof Element ? c : c?.parentElement;
        return e ? boxOf(e) : newRect();
      }
      getClientRects() { return [this.getBoundingClientRect()]; }
      toString() { return this.#take(false).textContent; }
      detach() {}
    }
    for (const target of [Range, Range.prototype]) {
      ['START_TO_START', 'START_TO_END', 'END_TO_END', 'END_TO_START'].forEach((name, value) =>
        defineProperty(target, name, { value, enumerable: true }));
    }
    tag(Range);
    class Selection {
      #range = null;
      constructor(key) { guard(key); }
      get rangeCount() { return this.#range ? 1 : 0; }
      get isCollapsed() { return this.#range?.collapsed ?? true; }
      get type() { return this.#range ? (this.isCollapsed ? 'Caret' : 'Range') : 'None'; }
      get anchorNode() { return this.#range?.startContainer ?? null; }
      get anchorOffset() { return this.#range?.startOffset ?? 0; }
      get focusNode() { return this.#range?.endContainer ?? null; }
      get focusOffset() { return this.#range?.endOffset ?? 0; }
      getRangeAt() {
        if (!this.#range) throw new DOMException('the index is out of range', 'IndexSizeError');
        return this.#range;
      }
      addRange(range) { this.#range ??= range; }
      removeRange(range) { if (this.#range === range) this.#range = null; }
      removeAllRanges() { this.#range = null; }
      empty() { this.#range = null; }
      collapse(node, offset = 0) {
        this.#range = null;
        if (!node) return;
        this.#range = new Range();
        this.#range.setStart(node, offset);
        this.#range.collapse(true);
      }
      selectAllChildren(node) { this.#range = new Range(); this.#range.selectNodeContents(node); }
      setBaseAndExtent(a, i, b, j) { this.#range = new Range(); this.#range.setStart(a, i); this.#range.setEnd(b, j); }
      containsNode() { return false; }
      toString() { return this.#range ? this.#range.toString() : ''; }
    }
    tag(Selection);
    const selection = new Selection(only);
    return { Range, Selection, selection };
  });
  const getSelection = () => values.selection ?? (the('Selection'), values.selection);

  // ----- the document -----

  // A document without a window, for `createHTMLDocument` and `DOMParser`: a
  // fragment dressed up as one. Its scripts never run.
  const inert = new WeakMap();
  const inertDocument = (html, type = 'text/html', shadows = false) => {
    const doc = document.createDocumentFragment();
    if (type === 'text/html') {
      const root = apply(nativeCreate, document, ['html']);
      native.setMarkup(root, html, shadows);
      doc.appendChild(root);
    } else native.setMarkup(doc, `${html}`.replace(/^\s*<\?xml[^>]*\?>/, ''));
    inert.set(doc, doc);
    const root = doc.firstElementChild;
    const part = (name) => ({ get: () => [...root?.children ?? []].find((c) => c.localName === name) ?? null, configurable: true });
    defineProperties(doc, {
      nodeType: { value: 9 },
      nodeName: { value: '#document' },
      documentElement: { get: () => doc.firstElementChild, configurable: true },
      head: part('head'),
      body: part('body'),
      title: {
        get: () => (doc.querySelector('title')?.textContent ?? '').trim(),
        set(v) {
          let title = doc.querySelector('title');
          if (!title) doc.head?.appendChild(title = apply(nativeCreate, document, ['title']));
          if (title) title.textContent = v;
        },
      },
      contentType: { value: type },
      defaultView: { value: null },
      location: { value: null },
      URL: { value: 'about:blank' },
      readyState: { value: 'complete' },
      compatMode: { value: 'CSS1Compat' },
      implementation: { value: document.implementation },
      cookie: { value: '', writable: true },
      adoptedStyleSheets: { value: [], writable: true },
      activeElement: { value: null },
    });
    for (const name of ['createElement', 'createElementNS', 'createTextNode', 'createComment',
      'createDocumentFragment', 'createRange', 'createTreeWalker', 'createNodeIterator', 'createEvent',
      'createAttribute', 'importNode']) {
      defineProperty(doc, name, { value: (...args) => document[name](...args) });
    }
    defineProperty(doc, 'adoptNode', { value: (node) => apply(Document.prototype.adoptNode, doc, [node]) });
    for (const name of ['getElementsByTagName', 'getElementsByClassName']) {
      defineProperty(doc, name, { value: (x) => doc.querySelectorAll(
        name === 'getElementsByTagName' ? x : `${x}`.trim().split(/\s+/).map((c) => '.' + CSS.escape(c)).join('')) });
    }
    dressAs(type === 'text/html' ? 'HTMLDocument' : 'XMLDocument', doc);
    return doc;
  };
  section('DOMImplementation DOMParser XMLSerializer', () => {
    class DOMImplementation {
      constructor(key) { guard(key); }
      hasFeature() { return true; }
      createHTMLDocument(title) {
        return inertDocument(title === undefined ? '' : `<title>${`${title}`.replace(/[<&]/g, (c) => `&#${c.charCodeAt()};`)}</title>`);
      }
      createDocument(ns, name) { return inertDocument(name ? `<${name}></${name}>` : '', 'application/xml'); }
      createDocumentType() { return document.doctype; }
    }
    tag(DOMImplementation);
    const implementation = new DOMImplementation(only);
    class DOMParser {
      parseFromString(text, type) { return inertDocument(`${text}`, `${type}`); }
    }
    tag(DOMParser);
    class XMLSerializer {
      serializeToString(node) {
        if (node instanceof Element) return node.outerHTML;
        const box = apply(nativeCreate, document, ['div']);
        box.appendChild(node.cloneNode(true));
        return box.innerHTML;
      }
    }
    tag(XMLSerializer);
    return { DOMImplementation, DOMParser, XMLSerializer, implementation };
  });
  define(Document, { parseHTMLUnsafe(html) { return inertDocument(`${html}`, 'text/html', true); } });

  const cookies = new Map();
  const CSS = {
    escape: (value) => `${value}`.replace(/[^]/gu, (c, i, all) => {
      const code = c.codePointAt(0);
      if (code === 0) return '\uFFFD';
      if (code < 32 || code === 127 || (/\d/.test(c) && (i === 0 || (i === 1 && all[0] === '-')))) {
        return `\\${code.toString(16)} `;
      }
      if (c === '-' && all.length === 1) return '\\-';
      return code >= 128 || /[\w-]/.test(c) ? c : `\\${c}`;
    }),
    // Knows the names of properties, not which values the engine handles.
    supports(property, value) {
      if (value !== undefined) return property.startsWith('--') || cssNameSet().has(`${property}`.toLowerCase());
      const conditions = `${property}`.match(/\(\s*(-{0,2}[a-z][\w-]*)\s*:/gi) ?? [`(${property}`];
      return conditions.every((c) => /^\(\s*--/.test(c) || cssNameSet().has(/[-a-z]+/i.exec(c)?.[0].toLowerCase()));
    },
  };
  const legacyEvents = {
    customevent: 'CustomEvent', mouseevent: 'MouseEvent', mouseevents: 'MouseEvent',
    uievent: 'UIEvent', uievents: 'UIEvent', keyboardevent: 'KeyboardEvent',
    messageevent: 'MessageEvent', focusevent: 'FocusEvent',
  };
  const list = (selector) => ({
    get() { return this.querySelectorAll(selector); },
    enumerable: true,
    configurable: true,
  });
  defineProperties(Document.prototype, {
    forms: list('form'), images: list('img'), scripts: list('script'), embeds: list('embed'),
    links: list('a[href], area[href]'), anchors: list('a[name]'),
  });
  define(Document.prototype, {
    // If the embedder has no cookies, they are kept for the lifetime of the
    // page and never sent.
    get cookie() {
      return native.cookie() ?? [...cookies].map(([k, v]) => (k ? `${k}=${v}` : v)).join('; ');
    },
    set cookie(text) {
      text = `${text}`;
      if (native.cookie(text)) return;
      const [pair, ...attributes] = text.split(';');
      const at = pair.indexOf('=');
      const name = at < 0 ? '' : pair.slice(0, at).trim();
      const gone = attributes.some((a) => {
        const [k, v = ''] = a.split('=');
        const key = k.trim().toLowerCase();
        return (key === 'max-age' && Number(v) <= 0) || (key === 'expires' && Date.parse(v) <= Date.now());
      });
      if (gone) cookies.delete(name);
      else if (cookies.size < 200 && pair.length < 4096) cookies.set(name, pair.slice(at + 1).trim());
    },
    get referrer() { return ''; },
    get domain() { return parts.hostname; },
    set domain(v) {},
    get characterSet() { return 'UTF-8'; },
    get charset() { return 'UTF-8'; },
    get inputEncoding() { return 'UTF-8'; },
    get contentType() { return 'text/html'; },
    get lastModified() { return new Date(timeOrigin).toLocaleString('en-US'); },
    get visibilityState() { return 'visible'; },
    get hidden() { return false; },
    get fullscreenElement() { return null; },
    get fullscreenEnabled() { return false; },
    get pointerLockElement() { return null; },
    get activeElement() {
      const active = native.focused(0);
      return active === null ? this.body : native.retarget(active, document);
    },
    get scrollingElement() { return this.documentElement; },
    get dir() { return this.documentElement?.dir ?? ''; },
    set dir(v) { this.documentElement?.setAttribute('dir', v); },
    get designMode() { return 'off'; },
    set designMode(v) {},
    get doctype() {
      for (let n = this.firstChild; n; n = n.nextSibling) if (n.nodeType === 10) return n;
      return null;
    },
    get implementation() { return values.implementation ?? (the('DOMImplementation'), values.implementation); },
    get styleSheets() {
      const all = [...this.querySelectorAll('style, link[rel~="stylesheet" i]')].map(sheetOf).filter(Boolean);
      return asList('StyleSheetList', all);
    },
    get adoptedStyleSheets() { return adoptedBy(document).proxy; },
    set adoptedStyleSheets(v) { adoptedBy(document).replace(v); },
    get fonts() { return values.fonts ?? (the('FontFace'), values.fonts); },
    get timeline() { return { currentTime: native.now() }; },
    hasFocus() { return true; },
    createEvent(kind) {
      const name = legacyEvents[`${kind}`.toLowerCase()];
      return name ? new (the(name))('') : new Event('');
    },
    createRange() { return new (the('Range'))(); },
    createTreeWalker(root, show = 0xffffffff, filter = null) { return new (the('TreeWalker'))(only, root, show, filter); },
    createNodeIterator(root, show = 0xffffffff, filter = null) { return new (the('NodeIterator'))(only, root, show, filter); },
    createAttribute(name) { return new (the('Attr'))(only, null, `${name}`.toLowerCase(), ''); },
    createCDATASection(text) { return this.createTextNode(text); },
    createProcessingInstruction(target, data) { return this.createComment(`?${target} ${data}?`); },
    importNode(node, deep = false) {
      const copy = node.cloneNode(deep);
      native.adopt(this, copy);
      upgradeTree(copy);
      return copy;
    },
    adoptNode(node) {
      if (node instanceof ShadowRoot) throw new DOMException('a shadow root stays with its host', 'HierarchyRequestError');
      if (native.adopt(this, node)) return node;
      const from = inert.get(node.getRootNode()) ?? document;
      node.parentNode?.removeChild(node);
      if (from !== this && definitions.size > 0) {
        for (const element of native.customElements(node)) {
          const adopted = upgraded.get(element)?.adopted;
          if (adopted) guarded(() => apply(adopted, element, [from, this]));
        }
      }
      return node;
    },
    getElementsByName(name) { return this.querySelectorAll(`[name="${CSS.escape(name)}"]`); },
    getElementsByTagNameNS(ns, name) { return this.getElementsByTagName(name); },
    getSelection,
    // Layout knows boxes, not stacking, so there is no good answer.
    elementFromPoint() { return this.body; },
    elementsFromPoint() { return this.body ? [this.body] : []; },
    getAnimations() { return []; },
    execCommand() { return false; },
    queryCommandSupported() { return false; },
    queryCommandEnabled() { return false; },
    async exitFullscreen() {},
    write(...text) {
      if (this.readyState === 'complete') {
        native.log(3, 'document.write after load would replace the page; ignored');
        return;
      }
      if (!native.write(text.join(''))) {
        native.log(3, 'document.write puts its markup behind the running script');
      }
    },
    writeln(...text) { this.write(...text, '\n'); },
    open() { return this; },
    close() {},
    clear() {},
  });

  section('FontFace', () => {
    // Fonts of the page load with its style sheets, not from script.
    class FontFace {
      constructor(family, source, descriptors) {
        Object.assign(this, { style: 'normal', weight: 'normal', status: 'loaded', ...descriptors });
        this.family = `${family}`;
        this.loaded = Promise.resolve(this);
      }
      load() { return this.loaded; }
    }
    tag(FontFace);
    const fonts = new EventTarget();
    const fontSet = new Set();
    define(fonts, {
      status: 'loaded',
      ready: Promise.resolve(fonts),
      check: () => true,
      load: async () => [],
      add(f) { fontSet.add(f); return fonts; },
      delete: (f) => fontSet.delete(f),
      clear: () => fontSet.clear(),
      has: (f) => fontSet.has(f),
      forEach: (f) => fontSet.forEach(f),
      get size() { return fontSet.size; },
      [Symbol.iterator]: () => fontSet.values(),
    });
    return { FontFace, fonts };
  });
