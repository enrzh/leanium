
  // ===== prelude_more.js: interfaces that pages test for, SVG, media lists =====

  // Lists that native code or the parts before make as arrays: with one of
  // these prototypes they pass for what a browser returns.
  const { [iterator]: listIterator, map: arrayMap, filter: arrayFilter } = arrayPrototype;
  const listClass = (name) => {
    const forms = name === 'HTMLOptionsCollection' || name === 'HTMLFormControlsCollection';
    const parent = forms ? HTMLCollection : name === 'RadioNodeList' ? NodeList
      : name === 'TextTrackList' ? EventTarget : undefined;
    const cls = illegal(name, parent);
    define(cls.prototype, { [iterator]: listIterator, item(i) { return this[i] ?? null; } });
    // These are still backed by arrays, not native live collections.
    if (forms) define(cls.prototype, {
      map: arrayMap, filter: arrayFilter,
      namedItem(key) { return listFind(this, (e) => e.id === key || e.name === key) ?? null; },
    });
    if (name === 'RadioNodeList') {
      const isRadio = (e) => e.localName === 'input' && e.type === 'radio';
      define(cls.prototype, {
        get value() { return listFind(this, (e) => isRadio(e) && e.checked)?.value ?? ''; },
        set value(v) {
          const radio = listFind(this, (e) => isRadio(e) && e.value === `${v}`);
          if (radio) radio.checked = true;
        },
      });
    }
    if (name === 'HTMLOptionsCollection') define(cls.prototype, internals.optionsMembers);
    if (!parent && name !== 'TextTrackCueList') define(cls.prototype, {
      get length() { return recordOf(this, name).length; },
    });
    if (name === 'DataTransferItemList') define(cls.prototype, {
      add(data, type = undefined) { need(arguments, 1); return recordOf(this, name).add(data, type); },
      remove(index) { need(arguments, 1); recordOf(this, name).remove(index >>> 0); },
      clear() { recordOf(this, name).clear(); },
    });
    if (name === 'DOMStringList') define(cls.prototype, {
      contains(s) {
        const { length } = recordOf(this, name);
        need(arguments, 1);
        const value = `${s}`;
        // The list has fixed entries even if script shadows its length.
        for (let i = 0; i < length; i++) if (this[i] === value) return true;
        return false;
      },
    });
    // `map` and `filter` return plain arrays.
    if (forms) defineProperty(cls, Symbol.species, { __proto__: null, value: Array });
    return cls;
  };
  lazy('StyleSheetList CSSRuleList FileList DataTransferItemList DOMRectList TouchList TextTrackList TextTrackCueList '
    + 'HTMLOptionsCollection HTMLFormControlsCollection RadioNodeList DOMStringList', listClass);
  // The plugins are not real ones: they say whether the browser shows PDF files itself. Their names
  // are those that the HTML standard has for all browsers ("PDF viewing support").
  const pluginList = (name, kind, fields) => {
    const cls = illegal(name, undefined, fields);
    define(cls.prototype, {
      get length() { return recordOf(this, name).list.length; },
      item(index) {
        const { list } = recordOf(this, name);
        need(arguments, 1);
        const at = index >>> 0;
        // Beyond its end a list has what the page has put in `Array.prototype`.
        return at < list.length ? list[at] : null;
      },
      namedItem(key) {
        const { list } = recordOf(this, name);
        need(arguments, 1);
        const wanted = `${key}`;
        return listFind(list, (one) => recordOf(one, kind)[kind === 'Plugin' ? 'name' : 'type'] === wanted) ?? null;
      },
      [Symbol.iterator]: A.values,
    });
    return cls;
  };
  lazy('PluginArray', (name) => {
    const cls = pluginList(name, 'Plugin');
    define(cls.prototype, { refresh() { recordOf(this, name); } });
    return cls;
  });
  lazy('MimeTypeArray', (name) => pluginList(name, 'MimeType'));
  lazy('Plugin', (name) => pluginList(name, 'MimeType', 'name description filename'));
  lazy('MimeType', (name) => illegal(name, undefined, 'type description suffixes enabledPlugin'));
  let pdfLists;
  const pdfPlugins = () => {
    if (pdfLists !== undefined) return pdfLists;
    // The entries by their numbers, which a page sees, and by their names, which it does not.
    // No page can delete one.
    const filled = (object, list, names) => {
      listEach(list, (value, i) => {
        defineProperty(object, i, { __proto__: null, value, enumerable: true });
      });
      listEach(list, (value, i) => defineProperty(object, names[i], { __proto__: null, value }));
      return object;
    };
    const description = 'Portable Document Format';
    const typeNames = showsPdf ? ['application/pdf', 'text/pdf'] : [];
    const names = showsPdf
      ? ['PDF Viewer', 'Chrome PDF Viewer', 'Chromium PDF Viewer', 'Microsoft Edge PDF Viewer', 'WebKit built-in PDF'] : [];
    const types = [], list = [];
    listEach(typeNames, (type, i) => { listPut(types, i, makeRecord('MimeType', { type, description, suffixes: 'pdf', enabledPlugin: null })); });
    listEach(names, (name, i) => {
      listPut(list, i, filled(makeRecord('Plugin', { name, description, filename: 'internal-pdf-viewer', list: types }), types, typeNames));
    });
    listEach(types, (one) => { recordOf(one, 'MimeType').enabledPlugin = list[0]; });
    return pdfLists = {
      plugins: filled(makeRecord('PluginArray', { list }), list, names),
      mimeTypes: filled(makeRecord('MimeTypeArray', { list: types }), types, typeNames),
    };
  };
  // Those of the window. Their lists are native, so none is made with `asList`.
  assign(values, { NodeList, HTMLCollection, HTMLAllCollection });
  const asList = (name, array) => {
    if (name === 'FileList' || name === 'StyleSheetList' || name === 'DOMRectList'
        || name === 'DOMStringList' || name === 'TouchList') {
      const result = makeRecord(name, { length: array.length });
      listEach(array, (value, i) => defineProperty(result, i, { __proto__: null, value, enumerable: true }));
      return result;
    }
    setPrototypeOf(array, the(name).prototype);
    // Sheets edit their rule arrays in place.
    if (name === 'CSSRuleList') saveRecord(array, name, { get length() { return array.length; } });
    return array;
  };

  // Indexed properties backed by a changing list. Never hand the
  // backing array to script, even when it replaces Proxy or an iterator.
  const ListProxy = window.Proxy;
  const indexedView = (name, read, data, replace = undefined) => {
    const index = (key) => typeof key === 'string' && apply(regexpExec, /^(?:0|[1-9]\d{0,8})$/, [key]);
    const view = new ListProxy(create(the(name).prototype), {
      __proto__: null,
      get(target, key, self) {
        if (!index(key)) return Reflect.get(target, key, self);
        const items = read();
        return +key < items.length ? items[key] : undefined;
      },
      set(target, key, value, self) {
        if (!index(key)) return Reflect.set(target, key, value, self);
        if (!replace) return false;
        replace(value, +key);
        return true;
      },
      has: (target, key) => index(key) ? +key < read().length : Reflect.has(target, key),
      defineProperty: (target, key, d) => !index(key) && Reflect.defineProperty(target, key, d),
      deleteProperty: (target, key) => index(key) ? +key >= read().length : Reflect.deleteProperty(target, key),
      preventExtensions: () => false,
      getOwnPropertyDescriptor(target, key) {
        if (!index(key)) return getOwnPropertyDescriptor(target, key);
        const items = read();
        if (+key < items.length) return { __proto__: null, value: items[key], writable: !!replace, enumerable: true, configurable: true };
      },
      ownKeys(target) {
        const items = read(), keys = [];
        for (let i = 0; i < items.length; i++) listPush(keys, '' + i);
        for (const key of each(ownKeys(target))) listPush(keys, key);
        return keys;
      },
    });
    return saveRecord(view, name, data);
  };

  // Interfaces of objects that only the engine makes. `what` is the parent, if
  // that is not Object.
  values.EventTarget = EventTarget;
  for (const { 0: names, 1: parent } of each([
    ['TimeRanges'],
    ['PerformanceLongTaskTiming PerformanceEventTiming LayoutShift', 'PerformanceEntry'],
  ])) lazy(names, (name) => illegal(name, parent && the(parent)));

  lazy('ResizeObserverSize', (name) => illegal(name, null, 'inlineSize blockSize'));
  lazy('IdleDeadline', (name) => {
    const cls = illegal(name, null, 'didTimeout');
    define(cls.prototype, {
      timeRemaining() { return Math.max(0, recordOf(this, name).end - native.now()); },
    });
    return cls;
  });
  lazy('ResizeObserverEntry', (name) => illegal(name, null,
    'target contentRect contentBoxSize borderBoxSize devicePixelContentBoxSize'));
  lazy('Touch', () => {
    class Touch {
      constructor(init) {
        const identifier = init?.identifier;
        const target = init?.target;
        if (identifier === undefined || target !== window && !native.nodeKind(target)
            && !apply(isPrototypeOf, EventTarget.prototype, [target])) throw new InvocationError('Invalid touch');
        saveRecord(this, 'Touch', {
          identifier: identifier | 0, target,
          screenX: +(init.screenX ?? 0), screenY: +(init.screenY ?? 0),
          clientX: +(init.clientX ?? 0), clientY: +(init.clientY ?? 0),
          pageX: +(init.pageX ?? 0), pageY: +(init.pageY ?? 0),
          radiusX: +(init.radiusX ?? 0), radiusY: +(init.radiusY ?? 0),
          rotationAngle: +(init.rotationAngle ?? 0), force: +(init.force ?? 0),
        });
      }
    }
    recordFields(Touch, 'identifier target screenX screenY clientX clientY pageX pageY radiusX radiusY rotationAngle force');
    tag(Touch);
    return Touch;
  });

  // Only install entry types for which the host supplies records.
  const timingNames = 'navigationStart fetchStart domainLookupStart domainLookupEnd connectStart connectEnd '
    + 'secureConnectionStart redirectStart redirectEnd unloadEventStart unloadEventEnd requestStart responseStart '
    + 'responseEnd domLoading domInteractive domContentLoadedEventStart domContentLoadedEventEnd domComplete loadEventStart loadEventEnd';
  lazy('PerformanceEntry PerformanceTiming PerformanceNavigation PerformanceServerTiming PerformanceMeasure '
    + 'PerformanceResourceTiming PerformanceNavigationTiming PerformancePaintTiming LargestContentfulPaint', (name) => {
    let parent, fields;
    switch (name) {
      case 'PerformanceEntry': fields = 'name entryType startTime duration'; break;
      case 'PerformanceTiming': fields = timingNames; break;
      case 'PerformanceNavigation': fields = 'type redirectCount'; break;
      case 'PerformanceServerTiming': fields = 'name duration description'; break;
      case 'PerformanceMeasure': return illegal(name, the('PerformanceEntry'), 'detail');
      case 'PerformanceNavigationTiming':
        parent = the('PerformanceResourceTiming');
        fields = 'unloadEventStart unloadEventEnd domInteractive domContentLoadedEventStart domContentLoadedEventEnd '
          + 'domComplete loadEventStart loadEventEnd type redirectCount activationStart';
        break;
      case 'PerformanceResourceTiming':
        parent = the('PerformanceEntry');
        fields = 'initiatorType nextHopProtocol workerStart redirectStart redirectEnd fetchStart domainLookupStart '
          + 'domainLookupEnd connectStart connectEnd secureConnectionStart requestStart responseStart responseEnd '
          + 'transferSize encodedBodySize decodedBodySize responseStatus serverTiming renderBlockingStatus';
        break;
      case 'LargestContentfulPaint':
        parent = the('PerformanceEntry');
        fields = 'renderTime loadTime size id url element paintTime';
        break;
      case 'PerformancePaintTiming': parent = the('PerformanceEntry'); fields = 'paintTime'; break;
    }
    const cls = illegal(name, parent, fields);
    define(cls.prototype, { toJSON() {
      const data = recordOf(this, name);
      return { ...data };
    } });
    if (name === 'PerformanceNavigation') {
      constants(cls, 'TYPE_NAVIGATE TYPE_RELOAD TYPE_BACK_FORWARD');
      for (const target of each([cls, cls.prototype])) {
        defineProperty(target, 'TYPE_RESERVED', { __proto__: null, value: 255, enumerable: true });
      }
    }
    return cls;
  });
  lazy('PerformanceObserverEntryList', (name) => {
    const cls = illegal(name);
    define(cls.prototype, {
      getEntries() { return copyOf(recordOf(this, name).entries); },
      getEntriesByName(key, type = undefined) {
        return listFilter(recordOf(this, name).entries, (e) => e.name === key && (type === undefined || e.entryType === type));
      },
      getEntriesByType(type) { return listFilter(recordOf(this, name).entries, (e) => e.entryType === type); },
    });
    return cls;
  });

  lazy('PerformanceMark', () => {
    class PerformanceMark extends the('PerformanceEntry') {
      constructor(name, options = undefined) {
        need(arguments, 1);
        the('performance');
        return internals.marked(name, options);
      }
    }
    recordFields(PerformanceMark, 'detail');
    tag(PerformanceMark);
    return PerformanceMark;
  });

  // The elements of SVG. What layout knows is their box.
  // The same live pair survives attribute changes. Only elements whose
  // attributes were read need a cache.
  let svgValues;
  const svgCache = (element) => {
    let attributes = (svgValues ??= new WeakMap()).get(element);
    if (!attributes) svgValues.set(element, attributes = create(null));
    return attributes;
  };
  const svgAttribute = (element, name, kind) => {
    const attributes = svgCache(element);
    if (attributes[name]) return attributes[name];
    if (kind === 'String' || kind === 'Number') return attributes[name] = makeRecord('SVGAnimated' + kind, { element, name });
    const data = (readonly) => makeRecord('SVG' + kind, { element, name, readonly });
    return attributes[name] = makeRecord('SVGAnimated' + kind, { baseVal: data(false), animVal: data(true) });
  };
  // Enumerations are numbered from one, with zero for unknown keywords.
  lazy('SVGAnimatedEnumeration', (name) => {
    const cls = illegal(name);
    const read = (object) => {
      const data = recordOf(object, name);
      const text = ownAttr(data.element, data.name);
      if (data.name === 'orient') return text === 'auto' ? 1 : text === 'auto-start-reverse' ? 0 : 2;
      return text === null ? data.initial : listIndexOf(data.words, text) + 1;
    };
    define(cls.prototype, {
      get baseVal() { return read(this); },
      set baseVal(v) {
        const data = recordOf(this, name);
        const index = (v >>> 0) - 1;
        if (index < 0 || index >= data.words.length) throw new InvocationError('Invalid SVG enumeration');
        svgWrite(data, data.words[index]);
      },
      get animVal() { return read(this); },
    });
    return cls;
  });
  const svgEnum = (proto, name, tokens, initial = 1) => {
    const words = apply(split, tokens, [' ']);
    accessor(proto, name, function get() {
      checkElement(this, svgSpace);
      if (!apply(isPrototypeOf, proto, [this])) badReceiver();
      const attributes = svgCache(this);
      return attributes[name] ??= makeRecord('SVGAnimatedEnumeration', { element: this, name, words, initial });
    });
  };
  const svgUnits = (p, name, initial) => svgEnum(p, name, 'userSpaceOnUse objectBoundingBox', initial);
  const svgProperties = (proto, names, kind, local) => {
    for (const name of each(apply(split, names, [' ']))) {
      accessor(proto, name, function get() {
        checkElement(this, svgSpace, local);
        if (!local && !apply(isPrototypeOf, proto, [this])) badReceiver();
        return svgAttribute(this, name, kind);
      });
    }
  };
  const lengths = (proto, list, local) => svgProperties(proto, list, 'Length', local);
  const viewAttributes = (proto, local) => {
    svgProperties(proto, 'viewBox', 'Rect', local);
    svgProperties(proto, 'preserveAspectRatio', 'PreserveAspectRatio', local);
  };
  const svgHref = (proto, local) => svgProperties(proto, 'href', 'String', local);
  lazy('SVGAnimatedLength SVGAnimatedRect SVGAnimatedPreserveAspectRatio SVGAnimatedAngle',
    (name) => illegal(name, null, 'baseVal animVal'));
  const svgFloat = window.parseFloat;
  const svgWrite = (data, value) => {
    if (data.readonly) throw new DOMException('read only', 'NoModificationAllowedError');
    putAttr(data.element, data.name, value);
  };
  lazy('SVGAnimatedString SVGAnimatedNumber', (name) => {
    const cls = illegal(name);
    const string = name === 'SVGAnimatedString';
    const read = (object) => {
      const data = recordOf(object, name);
      const text = ownAttr(data.element, data.name);
      if (string) return text ?? (data.name === 'href'
        ? native.attributeNS(data.element, 'http://www.w3.org/1999/xlink', 'href', 0) : null) ?? '';
      if (text === null) return 0;
      const value = svgFloat(text) || 0;
      return data.name === 'offset' && apply(cut, text, [-1]) === '%' ? value / 100 : value;
    };
    define(cls.prototype, {
      get baseVal() { return read(this); },
      set baseVal(v) { svgWrite(recordOf(this, name), string ? v : +v); },
      get animVal() { return read(this); },
    });
    return cls;
  });
  lazy('SVGRect SVGPreserveAspectRatio', (name) => {
    const cls = illegal(name);
    const rect = name === 'SVGRect';
    if (!rect) {
      constants(cls, 'SVG_PRESERVEASPECTRATIO_UNKNOWN SVG_PRESERVEASPECTRATIO_NONE SVG_PRESERVEASPECTRATIO_XMINYMIN '
        + 'SVG_PRESERVEASPECTRATIO_XMIDYMIN SVG_PRESERVEASPECTRATIO_XMAXYMIN SVG_PRESERVEASPECTRATIO_XMINYMID '
        + 'SVG_PRESERVEASPECTRATIO_XMIDYMID SVG_PRESERVEASPECTRATIO_XMAXYMID SVG_PRESERVEASPECTRATIO_XMINYMAX '
        + 'SVG_PRESERVEASPECTRATIO_XMIDYMAX SVG_PRESERVEASPECTRATIO_XMAXYMAX');
      constants(cls, 'SVG_MEETORSLICE_UNKNOWN SVG_MEETORSLICE_MEET SVG_MEETORSLICE_SLICE');
    }
    const aligns = ['', 'none', 'xMinYMin', 'xMidYMin', 'xMaxYMin', 'xMinYMid', 'xMidYMid',
      'xMaxYMid', 'xMinYMax', 'xMidYMax', 'xMaxYMax'];
    const read = (data) => {
      const s = ownAttr(data.element, data.name) ?? '';
      if (rect) {
        const m = apply(regexpExec, /^\s*([^,\s]+)[,\s]+([^,\s]+)[,\s]+([^,\s]+)[,\s]+([^,\s]+)\s*$/, [s]);
        const v = m && [+m[1], +m[2], +m[3], +m[4]];
        return v && listEvery(v, finiteSVG) ? v : [0, 0, 0, 0];
      }
      const m = apply(regexpExec, /^\s*(\w+)(?:\s+(meet|slice))?\s*$/, [s]);
      const at = listIndexOf(aligns, m?.[1]);
      return [at > 0 ? at : 6, m?.[2] === 'slice' ? 2 : 1];
    };
    listEach(rect ? ['x', 'y', 'width', 'height'] : ['align', 'meetOrSlice'], (key, i) => {
      accessor(cls.prototype, key, function get() { return read(recordOf(this, name))[i]; }, function set(v) {
        const data = recordOf(this, name);
        const parts = read(data);
        parts[i] = +v;
        if (rect) svgWrite(data, `${parts[0]} ${parts[1]} ${parts[2]} ${parts[3]}`);
        else {
          if (!aligns[parts[0]] || (parts[1] !== 1 && parts[1] !== 2)) throw new InvocationError('Invalid ratio');
          svgWrite(data, aligns[parts[0]] + (parts[1] === 2 ? ' slice' : ' meet'));
        }
      });
    });
    return cls;
  });
  const finiteSVG = Number.isFinite;
  // `transform` in the notation of the attribute, which has no units.
  const transformNames = ['', 'matrix', 'translate', 'scale', 'rotate', 'skewX', 'skewY'];
  // The text of a transform, and who wants to know when it is another one.
  let transformText;
  let watchTransform, detachedTransform, copyTransform;
  lazy('SVGTransform', () => {
    const newMatrix = (init) => new (the('DOMMatrix'))(init);
    class SVGTransform {
      #type = 1; #angle = 0; #text = 'matrix(1 0 0 1 0 0)'; #matrix; #changed = null; #read;
      constructor(key = undefined) {
        guardHeir(key);
        this.#matrix = newMatrix();
      }
      static {
        transformText = (t) => t.#text;
        copyTransform = (copy, t) => {
          copy.#type = t.#type;
          copy.#angle = t.#angle;
          copy.#text = t.#text;
          internals.copyMatrix(copy.#matrix, t.#matrix);
          return copy;
        };
        detachedTransform = (t) => {
          t.#read?.();
          return t.#changed === null ? t : copyTransform(new SVGTransform(only), t);
        };
        watchTransform = (t, changed, read) => {
          t.#changed = changed;
          t.#read = read;
          internals.watchMatrix(t.#matrix, read);
        };
      }
      #set(type, angle, numbers, make) {
        this.#read?.();
        if (this.#changed === only) throw new DOMException('read only', 'NoModificationAllowedError');
        if (!listEvery(numbers, Number.isFinite)) throw new TypeError('the value is not a finite number');
        this.#type = type;
        this.#angle = angle;
        internals.copyMatrix(this.#matrix, make());
        this.#text = `${transformNames[type]}(${numbers.join(' ')})`;
        this.#changed?.();
      }
      get type() { this.#read?.(); return this.#type; }
      get angle() { this.#read?.(); return this.#angle; }
      get matrix() { this.#read?.(); return this.#matrix; }
      setMatrix(m) {
        need(arguments, 1);
        const own = the('DOMMatrix').fromMatrix(m);
        this.#set(1, 0, [own.a, own.b, own.c, own.d, own.e, own.f], () => own);
      }
      setTranslate(x, y) {
        need(arguments, 2);
        this.#set(2, 0, [x = +x, y = +y], () => newMatrix().translate(x, y));
      }
      setScale(x, y) {
        need(arguments, 2);
        this.#set(3, 0, [x = +x, y = +y], () => newMatrix().scale(x, y));
      }
      setRotate(angle, x, y) {
        need(arguments, 3);
        this.#set(4, angle = +angle, [angle, x = +x, y = +y], () => newMatrix().translate(x, y).rotate(angle).translate(-x, -y));
      }
      setSkewX(angle) {
        need(arguments, 1);
        this.#set(5, angle = +angle, [angle], () => newMatrix().skewX(angle));
      }
      setSkewY(angle) {
        need(arguments, 1);
        this.#set(6, angle = +angle, [angle], () => newMatrix().skewY(angle));
      }
    }
    constants(SVGTransform, 'SVG_TRANSFORM_UNKNOWN SVG_TRANSFORM_MATRIX SVG_TRANSFORM_TRANSLATE SVG_TRANSFORM_SCALE SVG_TRANSFORM_ROTATE SVG_TRANSFORM_SKEWX SVG_TRANSFORM_SKEWY');
    tag(SVGTransform);
    return SVGTransform;
  });
  const newTransform = (matrix = undefined) => {
    const t = new (the('SVGTransform'))(only);
    if (matrix !== undefined) t.setMatrix(matrix);
    return t;
  };
  // Those of an attribute. What cannot be parsed counts as nothing.
  const parseTransforms = (text) => {
    const out = [];
    for (const { 1: name, 2: inside } of each(text.matchAll(/(\w+)\s*\(([^)]*)\)/g))) {
      const v = listMap(inside.match(/[-+]?(?:\d+\.?\d*|\.\d+)(?:e[-+]?\d+)?/gi) ?? [], Number);
      const t = newTransform();
      const count = v.length;
      if (name === 'matrix' && count === 6) t.setMatrix(new (the('DOMMatrix'))(v));
      else if (name === 'translate' && (count === 1 || count === 2)) t.setTranslate(v[0], v[1] ?? 0);
      else if (name === 'scale' && (count === 1 || count === 2)) t.setScale(v[0], v[1] ?? v[0]);
      else if (name === 'rotate' && (count === 1 || count === 3)) t.setRotate(v[0], v[1] ?? 0, v[2] ?? 0);
      else if (name === 'skewX' && count === 1) t.setSkewX(v[0]);
      else if (name === 'skewY' && count === 1) t.setSkewY(v[0]);
      else return [];
      listPush(out, t);
    }
    return out;
  };
  lazy('SVGAnimatedTransformList', (name) => illegal(name, null, 'baseVal animVal'));
  lazy('SVGTransformList', (name) => {
    const cls = illegal(name);
    const data = (self) => recordOf(self, name);
    define(cls.prototype, {
      get length() { return data(this).numberOfItems; },
      get numberOfItems() { return data(this).numberOfItems; },
      [iterator]: listIterator,
      getItem(i) { need(arguments, 1); return data(this).getItem(i); },
      clear() { data(this).clear(); },
      initialize(t) { need(arguments, 1); return data(this).initialize(t); },
      appendItem(t) { need(arguments, 1); return data(this).appendItem(t); },
      insertItemBefore(t, i) { need(arguments, 2); return data(this).insertItemBefore(t, i); },
      replaceItem(t, i) { need(arguments, 2); return data(this).replaceItem(t, i); },
      removeItem(i) { need(arguments, 1); return data(this).removeItem(i); },
      createSVGTransformFromMatrix(m) { need(arguments, 1); data(this); return newTransform(m ?? {}); },
      consolidate() { return data(this).consolidate(); },
    });
    return cls;
  });
  const transformList = (element, attribute = 'transform') => {
    const attributes = svgCache(element);
    if (attributes[attribute]) return attributes[attribute];
    let base, animated;
    return attributes[attribute] = makeRecord('SVGAnimatedTransformList', {
      get baseVal() { return base ??= transformItems(element, attribute, false); },
      get animVal() { return animated ??= transformItems(element, attribute, true); },
    });
  };
  const transformItems = (element, attribute, readonly) => {
    const list = [];
    let text;
    const write = () => {
      text = listMap(list, (t) => transformText(t)).join(' ');
      putAttr(element, attribute, text);
    };
    // Not from a list that the attribute no longer has.
    const changed = () => { if ((ownAttr(element, attribute) ?? '') === text) write(); };
    const put = (all) => {
      listEach(list, (t) => watchTransform(t, null));
      list.length = 0;
      listEach(all, (t) => {
        listPush(list, t);
        watchTransform(t, changed, read);
      });
    };
    // The attribute may be another one by now.
    const read = () => {
      const now = ownAttr(element, attribute) ?? '';
      if (now === text) return;
      text = now;
      let parsed;
      try { parsed = parseTransforms(now); } catch { parsed = []; }
      // A reference to an item (or just its matrix) follows its position.
      for (let i = parsed.length; i < list.length; i++) watchTransform(list[i], readonly ? only : null);
      listEach(parsed, (item, i) => {
        if (i < list.length) copyTransform(list[i], item);
        else {
          listPush(list, item);
          watchTransform(item, readonly ? only : changed, read);
        }
      });
      list.length = parsed.length;
    };
    const at = (i) => {
      read();
      if (!(i >>> 0 < list.length)) throw new DOMException('there is no such transform', 'IndexSizeError');
      return i >>> 0;
    };
    // Changes a copy, and gives back the one it is about.
    const edit = (t, change) => {
      read();
      if (!detachedTransform) throw new InvocationError('Expected an SVGTransform');
      t = detachedTransform(t);
      const all = listSlice(list);
      change(all, t);
      put(all);
      write();
      return t;
    };
    // Read through to the attribute even for indexed access after setAttribute.
    const current = () => { read(); return list; };
    const queries = {
      get numberOfItems() { read(); return list.length; },
      getItem: (i) => list[at(i)],
    };
    if (readonly) {
      const deny = () => { throw new DOMException('read only', 'NoModificationAllowedError'); };
      return indexedView('SVGTransformList', current, assign(queries, {
        clear: deny, initialize: deny, appendItem: deny, insertItemBefore: deny,
        replaceItem: deny, removeItem: deny, consolidate: deny,
      }));
    }
    const replaceItem = (t, i) => {
      const index = at(i);
      return edit(t, (all, item) => { all[index] = item; });
    };
    return indexedView('SVGTransformList', current, assign(queries, {
      clear: () => { put([]); write(); },
      initialize: (t) => edit(t, (all, item) => { all.length = 0; listPush(all, item); }),
      appendItem: (t) => edit(t, (all, item) => { listPush(all, item); }),
      insertItemBefore: (t, i) => edit(t, (all, item) => { listSplice(all, Math.min(i >>> 0, all.length), 0, item); }),
      replaceItem,
      removeItem: (i) => {
        const index = at(i), old = list[index];
        listSplice(list, index, 1);
        watchTransform(old, null);
        write();
        return old;
      },
      consolidate: () => {
        read();
        if (list.length === 0) return null;
        const t = newTransform(listReduce(list, (m, t) => m.multiply(t.matrix), new (the('DOMMatrix'))()));
        put([t]);
        write();
        return t;
      },
    }), replaceItem);
  };
  // What the shell knows about a shape or a text of a drawing.
  const svgQuery = (el, question) => native.computed(el, '-lean-svg ' + question);
  const svgNumbers = (text) => listMap(text.split(' '), Number);
  const svgMatrix = (el, question) => {
    const text = svgQuery(el, question);
    return text ? new (the('DOMMatrix'))(svgNumbers(text)) : null;
  };
  const newPoint = (x, y) => new (the('DOMPoint'))(x, y);
  const svgHit = (el, kind, point) => {
    const x = +(point?.x ?? 0);
    const y = +(point?.y ?? 0);
    return Number.isFinite(x) && Number.isFinite(y) && svgQuery(el, `${kind} ${x} ${y}`) === 'true';
  };
  // A character: the start of its baseline, its width, and how far its box goes
  // up and down from there.
  const svgCell = (el, at) => {
    const text = svgQuery(el, `text cell ${at >>> 0}`);
    if (!text) throw new DOMException('there is no such character', 'IndexSizeError');
    return svgNumbers(text);
  };
  const box = 'x y width height';
  Object.assign(members, {
    SVGGraphicsElement(p) {
      define(p, {
        getBBox() {
          const box = native.computed(this, '-lean-bbox');
          return box === undefined ? boxOf(this) : newRect(...each(svgNumbers(box)));
        },
        getCTM() { return svgMatrix(this, 'ctm'); },
        getScreenCTM() { return svgMatrix(this, 'screen'); },
        get transform() { return transformList(this); },
        get nearestViewportElement() { return this.ownerSVGElement; },
        get farthestViewportElement() { return this.ownerSVGElement?.farthestViewportElement ?? this.ownerSVGElement; },
      });
    },
    SVGGeometryElement(p) {
      svgProperties(p, 'pathLength', 'Number');
      define(p, {
        getTotalLength() { return +(svgQuery(this, 'length') ?? 0); },
        getPointAtLength(distance) {
          need(arguments, 1);
          distance = +distance;
          if (!Number.isFinite(distance)) throw new TypeError('the distance is not a finite number');
          const { 0: x, 1: y } = svgNumbers(svgQuery(this, `point ${distance}`) ?? '0 0');
          return newPoint(x, y);
        },
        isPointInFill(point = undefined) { return svgHit(this, 'fill', point); },
        isPointInStroke(point = undefined) { return svgHit(this, 'stroke', point); },
      });
    },
    SVGSVGElement(p) {
      lengths(p, box, 'svg');
      viewAttributes(p, 'svg');
      define(p, {
        createSVGPoint() { return newPoint(); },
        createSVGNumber() { checkElement(this, svgSpace, 'svg'); return makeRecord('SVGNumber', { value: 0 }); },
        createSVGLength() { checkElement(this, svgSpace, 'svg'); return makeRecord('SVGLength', { text: '0' }); },
        createSVGAngle() { checkElement(this, svgSpace, 'svg'); return makeRecord('SVGAngle', { text: '0' }); },
        createSVGRect() { return newRect(); },
        createSVGTransform() { return newTransform(); },
        createSVGTransformFromMatrix(m) { return newTransform(m ?? {}); },
        createSVGMatrix() { return new (the('DOMMatrix'))(); },
        getElementById(id) { return this.querySelector(`#${CSS.escape(id)}`); },
        get currentScale() { return 1; },
        get currentTranslate() { return new (the('DOMPoint'))(); },
        getCurrentTime() { return 0; },
        setCurrentTime() {}, pauseAnimations() {}, unpauseAnimations() {}, forceRedraw() {},
        animationsPaused() { return false; },
        suspendRedraw() { return 0; }, unsuspendRedraw() {}, unsuspendRedrawAll() {},
      });
    },
    SVGAElement(p) {
      svgHref(p, 'a');
      string(p, 'rel download hreflang type ping');
      keyword(p, 'referrerPolicy', policies);
      tokenProperty(p, 'relList', 'rel');
      svgProperties(p, 'target', 'String', 'a');
    },
    SVGCircleElement(p) { lengths(p, 'cx cy r', 'circle'); },
    SVGEllipseElement(p) { lengths(p, 'cx cy rx ry', 'ellipse'); },
    SVGRectElement(p) { lengths(p, `${box} rx ry`, 'rect'); },
    SVGLineElement(p) { lengths(p, 'x1 y1 x2 y2', 'line'); },
    SVGUseElement(p) { lengths(p, box, 'use'); svgHref(p, 'use'); },
    SVGImageElement(p) {
      lengths(p, box, 'image');
      svgHref(p, 'image');
      svgProperties(p, 'preserveAspectRatio', 'PreserveAspectRatio', 'image');
      keyword(p, 'crossOrigin', shares, null, 'anonymous');
    },
    SVGForeignObjectElement(p) { lengths(p, box, 'foreignObject'); },
    SVGMarkerElement(p) {
      lengths(p, 'refX refY markerWidth markerHeight', 'marker');
      viewAttributes(p, 'marker');
      svgEnum(p, 'markerUnits', 'userSpaceOnUse strokeWidth', 2);
      constants(p.constructor, 'SVG_MARKERUNITS_UNKNOWN SVG_MARKERUNITS_USERSPACEONUSE SVG_MARKERUNITS_STROKEWIDTH');
      constants(p.constructor, 'SVG_MARKER_ORIENT_UNKNOWN SVG_MARKER_ORIENT_AUTO SVG_MARKER_ORIENT_ANGLE');
      const marker = (el) => checkElement(el, svgSpace, 'marker');
      define(p, {
        get orientType() {
          return svgCache(marker(this)).orientType ??= makeRecord('SVGAnimatedEnumeration',
            { element: this, name: 'orient', words: ['auto', '0'] });
        },
        get orientAngle() { return svgAttribute(marker(this), 'orient', 'Angle'); },
        setOrientToAuto() { putAttr(marker(this), 'orient', 'auto'); },
        setOrientToAngle(angle) {
          need(arguments, 1);
          recordOf(angle, 'SVGAngle');
          putAttr(marker(this), 'orient', angle.valueAsString);
        },
      });
    },
    SVGClipPathElement(p) {
      svgUnits(p, 'clipPathUnits', 1);
      define(p, { get transform() { return transformList(checkElement(this, svgSpace, 'clipPath')); } });
    },
    SVGMaskElement(p) {
      lengths(p, box, 'mask');
      svgUnits(p, 'maskUnits', 2);
      svgUnits(p, 'maskContentUnits', 1);
    },
    SVGPatternElement(p) {
      lengths(p, box, 'pattern');
      viewAttributes(p, 'pattern');
      svgHref(p, 'pattern');
      svgUnits(p, 'patternUnits', 2);
      svgUnits(p, 'patternContentUnits', 1);
      define(p, { get patternTransform() { return transformList(checkElement(this, svgSpace, 'pattern'), 'patternTransform'); } });
    },
    SVGLinearGradientElement(p) { lengths(p, 'x1 y1 x2 y2', 'linearGradient'); },
    SVGRadialGradientElement(p) { lengths(p, 'cx cy r fx fy fr', 'radialGradient'); },
    SVGViewElement(p) { viewAttributes(p, 'view'); },
    SVGSymbolElement(p) { viewAttributes(p, 'symbol'); },
    SVGFEColorMatrixElement(p) {
      lengths(p, box, 'feColorMatrix');
      svgProperties(p, 'result', 'String', 'feColorMatrix');
      accessor(p, 'in1', function get() { return svgAttribute(checkElement(this, svgSpace, 'feColorMatrix'), 'in', 'String'); });
      accessor(p, 'values', function get() {
        const element = checkElement(this, svgSpace, 'feColorMatrix');
        return svgCache(element).values ??= makeRecord('SVGAnimatedNumberList',
          { baseVal: matrixNumbers(element, false), animVal: matrixNumbers(element, true) });
      });
      svgEnum(p, 'type', 'matrix saturate hueRotate luminanceToAlpha');
      constants(p.constructor, 'SVG_FECOLORMATRIX_TYPE_UNKNOWN SVG_FECOLORMATRIX_TYPE_MATRIX SVG_FECOLORMATRIX_TYPE_SATURATE SVG_FECOLORMATRIX_TYPE_HUEROTATE SVG_FECOLORMATRIX_TYPE_LUMINANCETOALPHA');
    },
    SVGFilterElement(p) {
      lengths(p, box, 'filter');
      svgHref(p, 'filter');
      svgUnits(p, 'filterUnits', 2);
      svgUnits(p, 'primitiveUnits', 1);
    },
    SVGStopElement(p) { svgProperties(p, 'offset', 'Number', 'stop'); },
    SVGTextPathElement(p) {
      svgHref(p, 'textPath');
      lengths(p, 'startOffset', 'textPath');
      svgEnum(p, 'method', 'align stretch');
      svgEnum(p, 'spacing', 'auto exact', 2);
      svgEnum(p, 'side', 'left right');
      constants(p.constructor, 'TEXTPATH_METHODTYPE_UNKNOWN TEXTPATH_METHODTYPE_ALIGN TEXTPATH_METHODTYPE_STRETCH');
      constants(p.constructor, 'TEXTPATH_SPACINGTYPE_UNKNOWN TEXTPATH_SPACINGTYPE_AUTO TEXTPATH_SPACINGTYPE_EXACT');
      constants(p.constructor, 'TEXTPATH_SIDETYPE_UNKNOWN TEXTPATH_SIDETYPE_LEFT TEXTPATH_SIDETYPE_RIGHT');
    },
    SVGGradientElement(p) {
      svgHref(p);
      svgUnits(p, 'gradientUnits', 2);
      svgEnum(p, 'spreadMethod', 'pad reflect repeat');
      constants(p.constructor, 'SVG_SPREADMETHOD_UNKNOWN SVG_SPREADMETHOD_PAD SVG_SPREADMETHOD_REFLECT SVG_SPREADMETHOD_REPEAT');
      define(p, { get gradientTransform() { return transformList(this, 'gradientTransform'); } });
    },
    SVGTextContentElement(p) {
      lengths(p, 'textLength');
      svgEnum(p, 'lengthAdjust', 'spacing spacingAndGlyphs');
      constants(p.constructor, 'LENGTHADJUST_UNKNOWN LENGTHADJUST_SPACING LENGTHADJUST_SPACINGANDGLYPHS');
      define(p, {
        getComputedTextLength() {
          return +(svgQuery(this, 'text length 0 4294967295') ?? boxOf(this).width);
        },
        getNumberOfChars() { return +(svgQuery(this, 'text count') ?? this.textContent.length); },
        getSubStringLength(at, count) {
          need(arguments, 2);
          const all = this.getNumberOfChars();
          if ((at >>>= 0) >= all) throw new DOMException('there is no such character', 'IndexSizeError');
          return +(svgQuery(this, `text length ${at} ${count >>> 0}`) ?? boxOf(this).width * Math.min(count >>> 0, all - at) / all);
        },
        getStartPositionOfChar(at) {
          need(arguments, 1);
          const { 0: x, 1: y } = svgCell(this, at);
          return newPoint(x, y);
        },
        getEndPositionOfChar(at) {
          need(arguments, 1);
          const { 0: x, 1: y, 2: width } = svgCell(this, at);
          return newPoint(x + width, y);
        },
        getExtentOfChar(at) {
          need(arguments, 1);
          const { 0: x, 1: y, 2: width, 3: up, 4: down } = svgCell(this, at);
          return newRect(x, y - up, width, up + down);
        },
      });
    },
    SVGStyleElement(p) {
      string(p, 'type media title');
      accessor(p, 'sheet', function get() { return sheetOf(this); });
    },
    SVGScriptElement(p) { svgHref(p, 'script'); string(p, 'type'); },
    MathMLElement(p) {
      bool(p, 'autofocus');
      define(p, focusMembers);
      inlineStyle(p, mathSpace);
      defineHandlers([p], apply(split, native.handlerNames(), [' ']), (self) => checkElement(self, mathSpace));
    },
  });

  // Text tracks: script finds the tracks of the markup, without their cues.
  lazy('TextTrack', () => illegal('TextTrack', EventTarget));
  lazy('TextTrackCue', () => illegal('TextTrackCue', EventTarget));
  lazy('VTTCue', () => {
    class VTTCue extends EventTarget {
      constructor(startTime, endTime, text) {
        super();
        Object.assign(this, {
          startTime: +startTime, endTime: +endTime, text: `${text}`, id: '', track: null, pauseOnExit: false,
          align: 'center', line: 'auto', position: 'auto', size: 100, snapToLines: true, vertical: '',
          onenter: null, onexit: null,
        });
      }
      getCueAsHTML() {
        const fragment = document.createDocumentFragment();
        fragment.append(this.text.replace(/<[^>]*>/g, ''));
        return fragment;
      }
    }
    as('TextTrackCue', VTTCue.prototype);
    tag(VTTCue);
    return VTTCue;
  });
  const makeTrack = (kind, label, language, id = '') => {
    const track = new (the('TextTrack'))(only);
    const cues = asList('TextTrackCueList', []);
    define(cues, { getCueById: (name) => listFind(cues, (c) => c.id === `${name}`) ?? null });
    define(track, {
      kind, label, language, id, mode: 'disabled', cues, activeCues: asList('TextTrackCueList', []),
      oncuechange: null, inBandMetadataTrackDispatchType: '',
      addCue(cue) {
        listPush(cues, cue);
        cue.track = track;
        listSort(cues, (a, b) => a.startTime - b.startTime);
      },
      removeCue(cue) {
        const at = listIndexOf(cues, cue);
        if (at < 0) throw new DOMException('the cue is not in the track', 'NotFoundError');
        listSplice(cues, at, 1);
      },
    });
    return track;
  };
  const elementTracks = new WeakMap();
  const trackOf = (element) => {
    let track = elementTracks.get(element);
    if (!track) {
      track = makeTrack(element.kind || 'subtitles', element.label, element.srclang, element.id);
      elementTracks.set(element, track);
    }
    return track;
  };
  const addedTracks = new WeakMap();
  const extend = (name, more) => {
    const before = members[name];
    members[name] = (p) => {
      before?.(p);
      more(p);
    };
  };
  extend('HTMLMediaElement', (p) => {
    constants(p.constructor, 'HAVE_NOTHING HAVE_METADATA HAVE_CURRENT_DATA HAVE_FUTURE_DATA HAVE_ENOUGH_DATA');
    constants(p.constructor, 'NETWORK_EMPTY NETWORK_IDLE NETWORK_LOADING NETWORK_NO_SOURCE');
    define(p, {
      get textTracks() {
        const list = listConcat(listMap([...each(this.querySelectorAll('track'))], trackOf), addedTracks.get(this) ?? []);
        asList('TextTrackList', list);
        define(list, {
          getTrackById: (id) => listFind(list, (t) => t.id === `${id}`) ?? null,
          onchange: null, onaddtrack: null, onremovetrack: null,
        });
        return list;
      },
      addTextTrack(kind, label = '', language = '') {
        const track = makeTrack(`${kind}`, `${label}`, `${language}`);
        track.mode = 'hidden';
        addedTracks.set(this, [...each(addedTracks.get(this) ?? []), track]);
        return track;
      },
    });
  });
  extend('HTMLTrackElement', (p) => {
    constants(p.constructor, 'NONE LOADING LOADED ERROR');
    define(p, { get track() { return trackOf(this); }, get readyState() { return 0; } });
  });
  extend('HTMLDataListElement', (p) => define(p, { get options() { return this.querySelectorAll('option'); } }));
  extend('HTMLMapElement', (p) => define(p, { get areas() { return this.querySelectorAll('area'); } }));
  extend('HTMLTableElement', (p) => define(p, {
    deleteTHead() { this.tHead?.remove(); },
    deleteTFoot() { this.tFoot?.remove(); },
    deleteCaption() { this.caption?.remove(); },
  }));
  for (const { 0: name, 1: type } of each([['HTMLFieldSetElement', 'fieldset'], ['HTMLOutputElement', 'output']])) {
    extend(name, (p) => {
      define(p, validity);
      define(p, { get type() { return type; }, get willValidate() { return false; } });
    });
  }
  extend('HTMLObjectElement', (p) => {
    define(p, formOf);
    define(p, { get contentDocument() { return null; }, get contentWindow() { return null; } });
  });

  define(Document.prototype, {
    createAttributeNS(ns, name) { return new (the('Attr'))(only, null, `${name}`, '', ns === '' ? null : ns); },
    queryCommandState(name) { return this === document && rare(7).edit(2, `${name}`) === true; },
    queryCommandIndeterm() { return false; },
    queryCommandValue(name) { return this === document ? internals.commandValue(`${name}`) : ''; },
    caretRangeFromPoint(x = 0, y = 0) {
      const at = this.caretPositionFromPoint(x, y);
      if (!at) return null;
      const range = this.createRange();
      range.setStart(at.offsetNode, at.offset);
      return range;
    },
  });

  constants(DOMException, '- INDEX_SIZE_ERR DOMSTRING_SIZE_ERR HIERARCHY_REQUEST_ERR WRONG_DOCUMENT_ERR '
    + 'INVALID_CHARACTER_ERR NO_DATA_ALLOWED_ERR NO_MODIFICATION_ALLOWED_ERR NOT_FOUND_ERR NOT_SUPPORTED_ERR '
    + 'INUSE_ATTRIBUTE_ERR INVALID_STATE_ERR SYNTAX_ERR INVALID_MODIFICATION_ERR NAMESPACE_ERR '
    + 'INVALID_ACCESS_ERR VALIDATION_ERR TYPE_MISMATCH_ERR SECURITY_ERR NETWORK_ERR ABORT_ERR URL_MISMATCH_ERR '
    + 'QUOTA_EXCEEDED_ERR TIMEOUT_ERR INVALID_NODE_TYPE_ERR DATA_CLONE_ERR');

  // What needs a word of the user. The browser asks him, and says later what came of it.
  const permissions = () => permissions.made ??= (() => {
    const waiting = new Map();
    const notices = new Map();
    let last = 0;
    // What the user has said since the page is there.
    let said;
    internals.permissionAnswered = (id, answer) => {
      const click = notices.get(id);
      if (click) {
        notices.delete(id);
        if (answer === '\x01click') click();
        return;
      }
      const settle = waiting.get(id);
      // The pointer is held from now on, and the next answer says that it is over.
      if (answer !== '\x01held') waiting.delete(id);
      settle?.(answer);
    };
    return {
      notifications: () => said ?? ['denied', 'default', 'granted'][rare(8).permission(0)] ?? 'denied',
      learn(answer) { if (answer === 'granted' || answer === 'denied') said = answer; },
      // By the numbers in events.rs. The answer is `null` if it is refused.
      ask: (what, ...more) => ownPromise(new Promise((resolve) => {
        const id = ++last;
        waiting.set(id, resolve);
        if (rare(8).permission(what, id, ...each(more))) return;
        waiting.delete(id);
        resolve(null);
      })),
      notify(title, body, done, click) {
        const id = ++last;
        waiting.set(id, (answer) => {
          if (answer === '\x01notice') {
            if (notices.size >= 64) notices.delete(notices.keys().next().value);
            notices.set(id, click);
          }
          done(answer !== null);
        });
        if (rare(8).permission(3, id, title, body)) return id;
        waiting.delete(id);
        later(() => done(false));
        return 0;
      },
      closeNotice(id) {
        if (waiting.delete(id) || notices.delete(id)) rare(8).permission(18, id);
      },
      // The same for what lasts: its number, or 0. It is `over` when the answer comes.
      hold(what, over, node, ticket) {
        const id = ++last;
        waiting.set(id, over);
        if (rare(8).permission(what, id, node, ticket)) return id;
        waiting.delete(id);
        return 0;
      },
      drop(id) { waiting.delete(id); },
    };
  })();
  lazy('Notification', () => {
    class Notification extends EventTarget {
      #number = 0;
      constructor(title, options) {
        super();
        Object.assign(this, { body: '', tag: '', icon: '', ...options, title: `${title}` });
        const done = (shown) => dispatch(this, new Event(shown ? 'show' : 'error'), true);
        if (permissions().notifications() !== 'granted') later(() => done(false));
        else this.#number = permissions().notify(this.title, String(this.body), done, () => dispatch(this, new Event('click'), true));
      }
      close() { permissions().closeNotice(this.#number); }
      static get permission() { return permissions().notifications(); }
      static async requestPermission(f) {
        if (permissions().notifications() === 'default') permissions().learn(await permissions().ask(2));
        const now = permissions().notifications();
        f?.(now);
        return now;
      }
      static get maxActions() { return 0; }
    }
    defineHandlers([Notification.prototype], ['click', 'close', 'error', 'show']);
    tag(Notification);
    return Notification;
  });
  lazy('ImageData', () => {
    class ImageData {
      constructor(a, b, c = undefined) {
        const given = typeof a === 'object';
        const { 0: width, 1: height } = given ? [b >>> 0, c === undefined ? a.length / 4 / b : c >>> 0] : [a >>> 0, b >>> 0];
        if (!width || !height || (given && a.length !== width * height * 4)) {
          throw new DOMException('the size does not fit', given ? 'InvalidStateError' : 'IndexSizeError');
        }
        const data = given ? a : new Uint8ClampedArray(width * height * 4);
        saveRecord(this, 'ImageData', { width, height, data, colorSpace: 'srgb', pixelFormat: 'rgba-unorm8' });
      }
    }
    recordFields(ImageData, 'width height data colorSpace pixelFormat');
    tag(ImageData);
    return ImageData;
  });
  // The files that stand for folders which were dropped, with the ways to what is in them.
  const droppedFolders = new WeakMap();
  // What `webkitGetAsEntry` gives. A folder is known by the files that are in it: a branch has its
  // name, the way to it, and by their names the branches and files below it.
  section('FileSystem FileSystemEntry FileSystemFileEntry FileSystemDirectoryEntry FileSystemDirectoryReader', () => {
    // So many at once.
    const SOME = 100;
    const branchOf = (name, up) => ({ name, up, way: `${up === null ? '' : up.way}/${name}`, below: new Map() });
    const grown = new WeakMap();
    const treeOf = (folder, files) => {
      let root = grown.get(folder);
      if (root !== undefined) return root;
      root = branchOf(folder.name, null);
      for (const { 0: path, 1: file } of each(files)) {
        const parts = apply(split, path, ['/']);
        let at = root;
        for (let i = 1; i < parts.length - 1; i++) {
          let next = at.below.get(parts[i]);
          if (next === undefined) at.below.set(parts[i], next = branchOf(parts[i], at));
          at = next;
        }
        at.below.set(parts[parts.length - 1], file);
      }
      grown.set(folder, root);
      return root;
    };
    const entryOf = (it, up) => (internals.isFile(it) ? new FileSystemFileEntry(only, it, up) : new FileSystemDirectoryEntry(only, it));
    class FileSystem {
      constructor(key) { guard(key); }
      get name() { return 'dropped'; }
    }
    tag(FileSystem);
    let system;
    class FileSystemEntry {
      #name; #up;
      constructor(key, name, up) {
        guard(key);
        this.#name = name;
        this.#up = up;
      }
      get isFile() { return false; }
      get isDirectory() { return false; }
      get name() { return this.#name; }
      get fullPath() { return `${this.#up === null ? '' : this.#up.way}/${this.#name}`; }
      get filesystem() { return system ??= new FileSystem(only); }
      getParent(callback) {
        if (callback === undefined || callback === null) return;
        callback = callbackArg(callback);
        // What was dropped is not in anything that the page knows.
        later(() => callback(this.#up === null ? this : entryOf(this.#up)));
      }
    }
    tag(FileSystemEntry);
    class FileSystemFileEntry extends FileSystemEntry {
      #file;
      constructor(key, file, up = null) {
        super(key, file?.name, up);
        this.#file = file;
      }
      get isFile() { return true; }
      file(callback) {
        callback = callbackArg(callback);
        later(() => callback(this.#file));
      }
    }
    tag(FileSystemFileEntry);
    class FileSystemDirectoryReader {
      #left;
      constructor(key, left) {
        guard(key);
        this.#left = left;
      }
      // An empty list is the end.
      readEntries(callback) {
        callback = callbackArg(callback);
        const some = listSplice(this.#left, 0, SOME);
        later(() => callback(listMap(some, ({ 0: it, 1: up }) => entryOf(it, up))));
      }
    }
    tag(FileSystemDirectoryReader);
    class FileSystemDirectoryEntry extends FileSystemEntry {
      #branch;
      constructor(key, branch) {
        super(key, branch?.name, branch?.up);
        this.#branch = branch;
      }
      get isDirectory() { return true; }
      createReader() {
        const branch = this.#branch;
        return new FileSystemDirectoryReader(only, listMap([...each(branch.below.values())], (it) => [it, branch]));
      }
      #find(path, folder, done, failed) {
        path = path === undefined || path === null ? '' : `${path}`;
        done = done === undefined || done === null ? null : callbackArg(done);
        failed = failed === undefined || failed === null ? null : callbackArg(failed);
        let it = this.#branch;
        let up = it.up;
        if (begins(path, '/')) {
          while (it.up !== null) it = it.up;
          // The way begins with the name of what was dropped.
          up = null;
          const root = `/${it.name}`;
          path = path === root ? '' : begins(path, `${root}/`) ? apply(cut, path, [root.length + 1]) : '\0';
        }
        for (const part of each(apply(split, path, ['/']))) {
          if (part === '' || part === '.') continue;
          if (part === '..') {
            if (it !== undefined) it = internals.isFile(it) ? undefined : it.up ?? it;
          } else {
            up = it;
            it = it === undefined || internals.isFile(it) ? undefined : it.below.get(part);
          }
        }
        const why = it === undefined ? 'NotFoundError' : internals.isFile(it) === folder ? 'TypeMismatchError' : null;
        if (why !== null) {
          if (failed !== null) later(() => failed(new DOMException('there is no such entry', why)));
        } else if (done !== null) later(() => done(entryOf(it, up)));
      }
      getFile(path, options, done, failed) { this.#find(path, false, done, failed); }
      getDirectory(path, options, done, failed) { this.#find(path, true, done, failed); }
    }
    tag(FileSystemDirectoryEntry);
    internals.entryFor = (file) => {
      const files = droppedFolders.get(file);
      return files === undefined ? new FileSystemFileEntry(only, file) : entryOf(treeOf(file, files));
    };
    return { FileSystem, FileSystemEntry, FileSystemFileEntry, FileSystemDirectoryEntry, FileSystemDirectoryReader };
  });
  let transferData, disableItem;
  lazy('DataTransferItem', () => {
    class DataTransferItem {
      #data;
      constructor(key, data) {
        guard(key);
        this.#data = data;
      }
      static {
        transferData = (item) => item.#data;
        disableItem = (item) => { item.#data = null; };
      }
      get kind() { return this.#data?.kind ?? ''; }
      get type() { return this.#data?.type ?? ''; }
      getAsString(callback) {
        if (callback != null && this.#data?.give) this.#data.give(callbackArg(callback));
      }
      getAsFile() { return this.#data?.file ?? null; }
      webkitGetAsEntry() {
        const file = this.getAsFile();
        if (file === null) return null;
        the('FileSystemEntry');
        return internals.entryFor(file);
      }
    }
    tag(DataTransferItem);
    return DataTransferItem;
  });
  section('Clipboard ClipboardItem', () => {
    const Blob = the('Blob');
    const formats = ['text/plain', 'text/html', 'image/png'];
    class ClipboardItem {
      #items = new Map(); #style;
      constructor(items, { presentationStyle = 'unspecified' } = {}) {
        for (const { 0: type, 1: data } of each(Object.entries(items))) this.#items.set(type.trim().toLowerCase(), data);
        if (this.#items.size === 0) throw new TypeError('there is nothing in the item');
        this.#style = `${presentationStyle}`;
      }
      get types() { return freeze([...each(this.#items.keys())]); }
      get presentationStyle() { return this.#style; }
      async getType(type) {
        if (!this.#items.has(type = `${type}`)) throw new DOMException(`the item has no ${type}`, 'NotFoundError');
        const data = await this.#items.get(type);
        return internals.isBlob(data) ? data : new Blob(each([`${data}`]), { type });
      }
      static supports(type) { return listIndexOf(formats, `${type}`.toLowerCase()) >= 0; }
    }
    tag(ClipboardItem);
    const refused = () => new DOMException('the page may not use the clipboard', 'NotAllowedError');
    // The browser decides about each text, and asks the user before a page gets one.
    class Clipboard extends EventTarget {
      constructor(key) {
        guard(key);
        super();
      }
      async writeText(text) {
        if (arguments.length === 0) throw new TypeError('there is no text');
        if (await permissions().ask(4, `${text}`) === null) throw refused();
      }
      async write(items) {
        let item;
        for (const candidate of each(pageSequence(items))) {
          if (item !== undefined || !(candidate instanceof ClipboardItem)) throw refused();
          item = candidate;
        }
        if (item === undefined) return;
        const types = item.types;
        for (const type of each(types)) if (listIndexOf(formats, type) < 0) throw refused();
        const parts = [undefined, undefined, undefined];
        for (const type of each(types)) {
          const blob = await item.getType(type);
          if (!internals.isBlob(blob) || (blob.type && apply(split, blob.type, [';', 1])[0] !== type)) throw refused();
          if (internals.blobSize(blob) > (type === 'image/png' ? 3 : 1) * 1048576) throw refused();
          if (types.length === 1 && type === 'text/plain') return this.writeText(await blob.text());
          parts[listIndexOf(formats, type)] = internals.blobBytes(blob);
        }
        if (await permissions().ask(17, ...each(parts)) === null) throw refused();
      }
      async read() {
        const answer = await permissions().ask(16);
        if (answer === null) throw refused();
        const parts = apply(split, answer, ['\n']);
        const data = Object.create(null);
        for (let i = 0; i < formats.length; i++) {
          if (parts[i] === '-') continue;
          const type = formats[i];
          data[type] = new Blob(only, { __proto__: null, bytes: rare(8).atob(parts[i], true), type });
        }
        return Object.keys(data).length ? [new ClipboardItem(data)] : [];
      }
      async readText() {
        const text = await permissions().ask(1);
        if (text === null) throw refused();
        return text;
      }
    }
    tag(Clipboard);
    let clipboard;
    internals.clipboard = () => clipboard ??= new Clipboard(only);
    return { Clipboard, ClipboardItem };
  });
  lazy('DataTransfer', () => {
    class DataTransfer {
      #data = new Map();
      #items = [];
      #list; #view;
      // 0: only the types can be seen, 1: all can be read, 2: and changed.
      #access = 2;
      #effect = 'none'; #allowed = 'none';
      #image = null;
      static {
        internals.makeTransfer = (told) => {
          const { 0: access, 1: allowed, 2: effect, 3: files } = told;
          const t = new DataTransfer();
          t.#allowed = allowed;
          t.#effect = effect;
          const list = [];
          const around = new Map();
          let i = 4;
          for (; i < 4 + files * 5; i += 5) {
            const { 0: id, 1: name, 2: size, 3: type, 4: lastModified } = listSlice(told, i, i + 5);
            if (access === 1 && typeof id === 'object' && id !== null) {
              listPush(list, new (the('File'))(only, name, { __proto__: null, bytes: id, type }));
              continue;
            }
            // What is in a folder comes as the way to it, and the page sees the folder.
            const end = apply(indexOf, name, ['/']);
            if (access === 0 || end <= 0) {
              listPush(list, access === 0 ? { type } : new (the('File'))(only, name, { file: [id, 0, size], type, lastModified }));
              continue;
            }
            const folder = apply(cut, name, [0, end]);
            let inside = around.get(folder);
            if (inside === undefined) {
              around.set(folder, inside = []);
              const stand = new (the('File'))([], folder);
              droppedFolders.set(stand, inside);
              listPush(list, stand);
            }
            const last = apply(cut, name, [apply(lastIndexOf, name, ['/']) + 1]);
            listPush(inside, [name, new (the('File'))(only, last, { file: [id, 0, size], type, lastModified, path: name })]);
          }
          t.#access = access;
          for (; i < told.length; i += 2) t.#text(told[i], told[i + 1]);
          listEach(list, (file) => t.#file(file));
          return t;
        };
        // After the event, nothing in it can be seen any more.
        internals.endTransfer = (t) => {
          const { 0: image = null, 1: x = 0, 2: y = 0 } = t.#image ?? [];
          const all = [t.#allowed, t.#effect, image, `${x}`, `${y}`, ...each(listFlat([...each(t.#data)]))];
          t.#image = null;
          t.#clear();
          t.#access = 0;
          return all;
        };
      }
      #append(data) {
        const item = new (the('DataTransferItem'))(only, data);
        listPush(this.#items, item);
        return item;
      }
      #file(file) {
        this.#list = undefined;
        return this.#append({ __proto__: null, kind: 'file', type: file.type, file: this.#access ? file : null });
      }
      #text(type, text) {
        const exists = this.#data.has(type);
        this.#data.set(type, text);
        if (!exists) return this.#append({ __proto__: null, kind: 'string', type, give: (f) => {
          const value = this.#data.get(type);
          if (this.#access > 0) later(() => f(value));
        } });
      }
      #clear() {
        for (const item of each(this.#items)) disableItem(item);
        this.#items.length = 0;
        this.#data.clear();
        this.#list = undefined;
      }
      get types() { return freeze([...each(this.#data.keys()), ...each(this.#items.length > this.#data.size ? ['Files'] : [])]); }
      get dropEffect() { return this.#effect; }
      set dropEffect(v) { if (/^(?:none|copy|link|move)$/.test(v = `${v}`)) this.#effect = v; }
      get effectAllowed() { return this.#allowed; }
      set effectAllowed(v) {
        if (this.#access === 2 && /^(?:none|copy|copyLink|copyMove|link|linkMove|move|all|uninitialized)$/.test(v = `${v}`)) this.#allowed = v;
      }
      // Before the drop only their number can be seen, in `items`.
      get files() {
        if (this.#list) return this.#list;
        const files = [];
        for (const item of each(this.#items)) {
          const { file } = transferData(item);
          if (file) listPush(files, file);
        }
        return this.#list = freeze(asList('FileList', files));
      }
      get items() {
        if (this.#view) return this.#view;
        const read = () => this.#items;
        const add = (data, type) => {
          if (this.#access !== 2) return null;
          if (internals.isFile(data)) return this.#file(data);
          if (type === undefined) throw new TypeError('the data is not a File, and has no type');
          const text = `${data}`;
          type = DataTransfer.#type(type);
          if (this.#data.has(type)) throw new DOMException('there is data of this type', 'NotSupportedError');
          return this.#text(type, text);
        };
        const remove = (i) => {
          if (this.#access !== 2) throw new DOMException('the data cannot be changed', 'InvalidStateError');
          if (i >= this.#items.length) return;
          const item = this.#items[i], data = transferData(item);
          if (data.kind === 'string') this.#data.delete(data.type);
          else this.#list = undefined;
          listSplice(this.#items, i, 1);
          disableItem(item);
        };
        const clear = () => { if (this.#access === 2) this.#clear(); };
        return this.#view = indexedView('DataTransferItemList', read, {
          get length() { return read().length; }, add, remove, clear,
        });
      }
      static #type(type) {
        type = `${type}`.toLowerCase();
        return type === 'text' ? 'text/plain' : type === 'url' ? 'text/uri-list' : type;
      }
      getData(type) { return this.#access === 0 ? '' : this.#data.get(DataTransfer.#type(type)) ?? ''; }
      setData(type, text) {
        if (this.#access !== 2) return;
        this.#text(DataTransfer.#type(type), `${text}`);
      }
      clearData(type) {
        if (this.#access !== 2) return;
        if (type === undefined) this.#data.clear();
        else this.#data.delete(DataTransfer.#type(type));
        this.#items = listFilter(this.#items, (item) => {
          const data = transferData(item);
          if (data.kind === 'file' || this.#data.has(data.type)) return true;
          disableItem(item);
          return false;
        });
      }
      setDragImage(image, x, y) {
        if (arguments.length < 3) throw new TypeError('setDragImage takes an element and a place in it');
        if (!(image instanceof Element)) throw new TypeError('the image is not an element');
        if (this.#access === 2) this.#image = [image, x | 0, y | 0];
      }
    }
    tag(DataTransfer);
    return DataTransfer;
  });
  define(DocumentType.prototype, {
    get publicId() { return rare(5).doctypePart(this, 0); },
    get systemId() { return rare(5).doctypePart(this, 1); },
  });
  const { HTMLDocument } = window;
  values.HTMLDocument = HTMLDocument;
  tag(HTMLDocument);
  for (const cls of each([Node, Document, HTMLDocument, DocumentFragment, DocumentType, CharacterData, Text,
    Comment, Element, HTMLElement, SVGElement, ShadowRoot])) inheritStatics(cls.prototype);
  lazy('XMLDocument', () => illegal('XMLDocument', Document));

  // ----- crypto.subtle -----

  // Digests, HMAC, AES, PBKDF2, HKDF and the check of ECDSA signatures. Everything is
  // computed at once; the promises are for the look of it.
  const makeCrypto = () => {
    const lent = native.part(3);
    const HASHES = ['SHA-1', 'SHA-256', 'SHA-384', 'SHA-512'];
    const CURVES = ['P-256', 'P-384'];
    const USAGES = { HMAC: ['sign', 'verify'], 'AES-GCM': ['encrypt', 'decrypt', 'wrapKey', 'unwrapKey'],
      'AES-CBC': ['encrypt', 'decrypt', 'wrapKey', 'unwrapKey'], 'AES-CTR': ['encrypt', 'decrypt', 'wrapKey', 'unwrapKey'],
      PBKDF2: ['deriveBits', 'deriveKey'], HKDF: ['deriveBits', 'deriveKey'], ECDSA: ['verify'] };
    const CIPHERS = ['AES-GCM', 'AES-CBC', 'AES-CTR'];
    const SECRETS = ['PBKDF2', 'HKDF'];
    // What comes before the point in a SubjectPublicKeyInfo, by curve.
    const SPKI = ['3059301306072a8648ce3d020106082a8648ce3d030107034200', '3076301006072a8648ce3d020106052b81040022036200'];
    const fail = (name, message) => { throw new DOMException(message, name); };
    const input = (data) => {
      const kind = native.kind(data);
      if (kind !== 6 && kind !== 7) throw new TypeError('the data is neither an ArrayBuffer nor a view of one');
      return bytesOf(data).slice();
    };
    const nameOf = (list, algorithm, what) => {
      const wanted = `${typeof algorithm === 'object' && algorithm !== null ? algorithm.name : algorithm}`.toUpperCase();
      return listFind(list, (name) => name === wanted) ?? fail('NotSupportedError', `the ${what} '${wanted}' is not supported`);
    };
    const hashOf = (algorithm) => HASHES.indexOf(nameOf(HASHES, algorithm, 'hash'));
    const curveOf = (algorithm) => {
      const i = CURVES.indexOf(algorithm.namedCurve);
      return i < 0 ? fail('NotSupportedError', `the curve '${algorithm.namedCurve}' is not supported`) : i;
    };
    const fromBase64Url = (text) => {
      try {
        return Uint8Array.from(rare(8).atob(`${text}`.replace(/-/g, '+').replace(/_/g, '/')), (c) => c.charCodeAt(0));
      } catch {
        return fail('DataError', 'the key is not in base64url');
      }
    };
    const toBase64Url = (bytes) => rare(8).btoa(String.fromCharCode(...each(bytes)))
      .replace(/\+/g, '-').replace(/\//g, '_').replace(/=/g, '');
    const hexOf = (bytes) => Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('');

    // What script may not have is read from the private fields only: a page can
    // replace the getters of a key, and the methods of arrays.
    let keyFor;
    let detailsOf;
    class CryptoKey {
      #type; #extractable; #algorithm; #usages; #bytes;
      constructor(key, type, extractable, algorithm, usages, bytes) {
        guard(key);
        this.#type = type;
        this.#extractable = !!extractable;
        this.#algorithm = freeze(algorithm);
        this.#usages = freeze(usages);
        this.#bytes = bytes;
      }
      static {
        keyFor = (key, name, usage) => {
          if (typeof key !== 'object' || key === null || !(#bytes in key)) throw new TypeError('the key is not a CryptoKey');
          if (name !== null && key.#algorithm.name !== name) fail('InvalidAccessError', `the key is not for ${name}`);
          let allowed = usage === null;
          for (let i = 0; !allowed && i < key.#usages.length; i++) allowed = key.#usages[i] === usage;
          if (!allowed) fail('InvalidAccessError', `the key is not for '${usage}'`);
          return key.#bytes;
        };
        detailsOf = (key) => ({ __proto__: null, extractable: key.#extractable, algorithm: key.#algorithm, usages: key.#usages });
      }
      get type() { return this.#type; }
      get extractable() { return this.#extractable; }
      get algorithm() { return this.#algorithm; }
      get usages() { return this.#usages; }
    }
    tag(CryptoKey);

    const usagesOf = (name, usages) => {
      const all = [...each(new Set(each(listMap([...each(pageSequence(usages))], String))))];
      if (listSome(all, (u) => !USAGES[name].includes(u))) fail('SyntaxError', `a key for ${name} cannot have these usages`);
      return all;
    };
    const makeSecret = (name, algorithm, bytes, extractable, usages) => {
      if (usages.length === 0) fail('SyntaxError', 'the key has no usages');
      if (SECRETS.includes(name)) {
        if (extractable) fail('SyntaxError', 'what keys are made of is not extractable');
        return new CryptoKey(only, 'secret', false, { name }, usages, bytes);
      }
      const length = bytes.length * 8;
      if (name === 'HMAC') {
        if (length === 0) fail('DataError', 'the key is empty');
        const full = { name, hash: freeze({ name: HASHES[hashOf(algorithm.hash)] }), length };
        return new CryptoKey(only, 'secret', extractable, full, usages, bytes);
      }
      if (![128, 192, 256].includes(length)) fail('DataError', 'an AES key has 128, 192 or 256 bits');
      return new CryptoKey(only, 'secret', extractable, { name, length }, usages, bytes);
    };
    // The parameters of AES-GCM, as native.aesGcm() takes them.
    const gcm = (encrypt, algorithm, key, data) => {
      if ((algorithm.tagLength ?? 128) !== 128) fail('NotSupportedError', 'only tags of 128 bits are supported');
      const iv = input(algorithm.iv);
      if (iv.length !== 12 && iv.length !== 16) fail('NotSupportedError', 'only vectors of 12 or 16 bytes are supported');
      const more = algorithm.additionalData === undefined ? new Uint8Array() : input(algorithm.additionalData);
      const bytes = keyFor(key, 'AES-GCM', encrypt ? 'encrypt' : 'decrypt');
      return (lent.aesGcm(encrypt, bytes, iv, input(data), more) ?? fail('OperationError', 'the message is not authentic')).buffer;
    };

    const cipher = (encrypt, algorithm, key, data) => {
      const name = nameOf(CIPHERS, algorithm, 'algorithm');
      if (name === 'AES-GCM') return gcm(encrypt, algorithm, key, data);
      const start = input(name === 'AES-CBC' ? algorithm.iv : algorithm.counter);
      const count = name === 'AES-CBC' ? 0 : Number(algorithm.length);
      if (start.length !== 16 || (name === 'AES-CTR' && !(Number.isInteger(count) && count > 0 && count <= 128))) {
        fail('OperationError', 'the vector or the counter does not fit');
      }
      const bytes = keyFor(key, name, encrypt ? 'encrypt' : 'decrypt');
      return (lent.aes(encrypt, bytes, start, count, input(data)) ?? fail('OperationError', 'the message does not fit')).buffer;
    };
    // PBKDF2 (RFC 8018) and HKDF (RFC 5869).
    const derive = (algorithm, key, usage, bits) => {
      const name = nameOf(SECRETS, algorithm, 'algorithm');
      const secret = keyFor(key, name, usage);
      const hash = hashOf(algorithm.hash);
      const salt = input(algorithm.salt);
      if (!Number.isInteger(bits / 8) || bits < 0 || bits > 1 << 20) fail('OperationError', 'the length does not fit');
      const size = bits / 8;
      if (name === 'PBKDF2') {
        const rounds = Number(algorithm.iterations);
        if (!Number.isInteger(rounds) || rounds < 1 || rounds > 0xffffffff) fail('OperationError', 'the number of iterations does not fit');
        return lent.pbkdf2(hash, secret, salt, rounds, size) ?? fail('OperationError', 'there are too many iterations');
      }
      const info = input(algorithm.info);
      const step = [20, 32, 48, 64][hash];
      if (size > 255 * step) fail('OperationError', 'the length does not fit');
      const drawn = lent.hmac(hash, salt.length ? salt : new Uint8Array(step), secret);
      const all = [];
      let last = new Uint8Array();
      for (let i = 1; (i - 1) * step < size; i++) all[i - 1] = last = lent.hmac(hash, drawn, joinBytes([last, info, Uint8Array.of(i)]));
      return joinBytes(all).slice(0, size);
    };
    const lengthOf = (name, algorithm) => {
      const bits = Number(algorithm.length ?? (name === 'HMAC' ? [512, 512, 1024, 1024][hashOf(algorithm.hash)] : 0));
      if (!Number.isInteger(bits / 8) || bits <= 0 || bits > 65536) fail('OperationError', 'a key cannot have this length');
      return bits;
    };

    class SubtleCrypto {
      constructor(key) { guard(key); }
      async digest(algorithm, data) { return lent.digest(hashOf(algorithm), input(data)).buffer; }
      async importKey(format, data, algorithm, extractable, usages) {
        const name = nameOf(Object.keys(USAGES), algorithm, 'algorithm');
        const all = usagesOf(name, usages);
        if (!['raw', 'jwk', 'spki'].includes(format) || (format === 'spki' && name !== 'ECDSA')) {
          fail('NotSupportedError', `the format '${format}' is not supported`);
        }
        const bytes = format === 'jwk' ? null : input(data);
        if (format === 'jwk' && data.kty !== (name === 'ECDSA' ? 'EC' : 'oct')) fail('DataError', 'the type of the key does not fit');
        if (format === 'jwk' && extractable && data.ext === false) fail('DataError', 'the key may not be extractable');
        if (name !== 'ECDSA') return makeSecret(name, algorithm, bytes ?? fromBase64Url(data.k), extractable, all);
        const curve = curveOf(algorithm);
        const size = [32, 48][curve];
        let point = bytes;
        if (format === 'jwk') {
          if (data.d !== undefined) fail('NotSupportedError', 'private keys are not supported');
          if (data.crv !== CURVES[curve]) fail('DataError', 'the key is for another curve');
          const { 0: x, 1: y } = [fromBase64Url(data.x), fromBase64Url(data.y)];
          if (x.length !== size || y.length !== size) fail('DataError', 'the key has the wrong length');
          point = joinBytes([Uint8Array.of(4), x, y]);
        } else if (format === 'spki') {
          const start = SPKI[curve].length / 2;
          if (hexOf(bytes.subarray(0, start)) !== SPKI[curve]) fail('DataError', 'the key is not one for this curve');
          point = bytes.slice(start);
        }
        const fits = point.length === 2 * size + 1 && point[0] === 4;
        // `null` for a point that is not on the curve.
        if (!fits || lent.ecdsaVerify(curve, 1, point, point, point) === null) fail('DataError', 'the key is not a point of the curve');
        return new CryptoKey(only, 'public', extractable, { name, namedCurve: CURVES[curve] }, all, point);
      }
      async exportKey(format, key) {
        const bytes = keyFor(key, null, null);
        const { extractable, algorithm, usages } = detailsOf(key);
        if (!extractable) fail('InvalidAccessError', 'the key is not extractable');
        const { name, namedCurve, hash, length } = algorithm;
        if (format === 'raw') return bytes.slice().buffer;
        const common = { key_ops: [...each(usages)], ext: true };
        if (format === 'jwk' && name === 'ECDSA') {
          const middle = (bytes.length + 1) / 2;
          return { kty: 'EC', crv: namedCurve, x: toBase64Url(bytes.subarray(1, middle)), y: toBase64Url(bytes.subarray(middle)), ...common };
        }
        if (format === 'jwk') {
          return { kty: 'oct', k: toBase64Url(bytes), alg: name === 'HMAC' ? `HS${hash.name.slice(4)}` : `A${length}${name.slice(4)}`, ...common };
        }
        if (format === 'spki' && name === 'ECDSA') {
          const head = SPKI[CURVES.indexOf(namedCurve)].match(/../g);
          return joinBytes([Uint8Array.from(head, (h) => parseInt(h, 16)), bytes]).buffer;
        }
        return fail('NotSupportedError', `the format '${format}' is not supported`);
      }
      async generateKey(algorithm, extractable, usages) {
        const name = nameOf(['HMAC', ...each(CIPHERS)], algorithm, 'algorithm');
        const all = usagesOf(name, usages);
        return makeSecret(name, algorithm, rare(8).random(lengthOf(name, algorithm) / 8), extractable, all);
      }
      async deriveBits(algorithm, key, length = null) {
        if (length === null) fail('OperationError', 'the length is missing');
        return derive(algorithm, key, 'deriveBits', Number(length)).buffer;
      }
      async deriveKey(algorithm, key, wanted, extractable, usages) {
        const name = nameOf(['HMAC', ...each(CIPHERS), ...each(SECRETS)], wanted, 'algorithm');
        const all = usagesOf(name, usages);
        const bits = SECRETS.includes(name) ? 256 : lengthOf(name, wanted);
        return makeSecret(name, wanted, derive(algorithm, key, 'deriveKey', bits), extractable, all);
      }
      async sign(algorithm, key, data) {
        nameOf(['HMAC'], algorithm, 'algorithm');
        const bytes = keyFor(key, 'HMAC', 'sign');
        return lent.hmac(hashOf(detailsOf(key).algorithm.hash), bytes, input(data)).buffer;
      }
      async verify(algorithm, key, signature, data) {
        const name = nameOf(['HMAC', 'ECDSA'], algorithm, 'algorithm');
        const bytes = keyFor(key, name, 'verify');
        const given = input(signature);
        if (name === 'ECDSA') {
          return lent.ecdsaVerify(CURVES.indexOf(detailsOf(key).algorithm.namedCurve), hashOf(algorithm.hash), bytes, given, input(data));
        }
        const right = lent.hmac(hashOf(detailsOf(key).algorithm.hash), bytes, input(data));
        // Takes the same time wherever they differ.
        let different = right.length ^ given.length;
        for (let i = 0; i < right.length; i++) different |= right[i] ^ given[i];
        return different === 0;
      }
      async encrypt(algorithm, key, data) {
        return cipher(true, algorithm, key, data);
      }
      async decrypt(algorithm, key, data) {
        return cipher(false, algorithm, key, data);
      }
    }
    const missing = (name) => ({ async [name]() { fail('NotSupportedError', `${name}() is not supported`); } });
    for (const name of each(['wrapKey', 'unwrapKey'])) define(SubtleCrypto.prototype, missing(name));
    tag(SubtleCrypto);
    return { CryptoKey, SubtleCrypto, subtle: new SubtleCrypto(only) };
  };
  let cryptoParts;
  const cryptography = () => cryptoParts ??= makeCrypto();
  lazy('CryptoKey SubtleCrypto', (name) => cryptography()[name]);
