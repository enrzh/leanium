  // SVG 2 basic data types. Created values own their text. The base and
  // animated values of an attribute read it again on every access.
  lazy('SVGUnitTypes', (name) => {
    const cls = illegal(name);
    constants(cls, 'SVG_UNIT_TYPE_UNKNOWN SVG_UNIT_TYPE_USERSPACEONUSE SVG_UNIT_TYPE_OBJECTBOUNDINGBOX');
    return cls;
  });
  lazy('SVGNumber SVGLength SVGAngle', (name) => {
    const cls = illegal(name);
    const number = (v) => {
      v = +v;
      if (!finiteSVG(v)) throw new InvocationError('Expected a finite number');
      return v;
    };
    if (name === 'SVGNumber') {
      define(cls.prototype, {
        get value() { return recordOf(this, name).value; },
        set value(v) { recordOf(this, name).value = number(v); },
      });
      return cls;
    }
    const angle = name === 'SVGAngle';
    const units = angle ? [null, '', 'deg', 'rad', 'grad']
      : [null, '', '%', 'em', 'ex', 'px', 'cm', 'mm', 'in', 'pt', 'pc'];
    const scales = angle ? [0, 1, 1, 180 / Math.PI, 0.9]
      : [0, 1, 0, 0, 0, 1, 96 / 2.54, 96 / 25.4, 96, 96 / 72, 16];
    constants(cls, angle
      ? 'SVG_ANGLETYPE_UNKNOWN SVG_ANGLETYPE_UNSPECIFIED SVG_ANGLETYPE_DEG SVG_ANGLETYPE_RAD SVG_ANGLETYPE_GRAD'
      : 'SVG_LENGTHTYPE_UNKNOWN SVG_LENGTHTYPE_NUMBER SVG_LENGTHTYPE_PERCENTAGE SVG_LENGTHTYPE_EMS SVG_LENGTHTYPE_EXS '
        + 'SVG_LENGTHTYPE_PX SVG_LENGTHTYPE_CM SVG_LENGTHTYPE_MM SVG_LENGTHTYPE_IN SVG_LENGTHTYPE_PT SVG_LENGTHTYPE_PC');
    const unit = (id) => {
      id &= 65535;
      if (!id || id >= units.length) throw new DOMException('Invalid unit', 'NotSupportedError');
      return id;
    };
    const scale = (data, id) => {
      if (scales[id]) return scales[id];
      const el = data.element;
      if (!el) return 0;
      if (id === 3 || id === 4) {
        const em = svgFloat(native.computed(el, 'font-size') ?? '16');
        return id === 3 ? em : em / 2;
      }
      const viewport = el.ownerSVGElement;
      if (!viewport) return 0;
      const box = svgAttribute(viewport, 'viewBox', 'Rect').baseVal;
      const width = box.width || viewport.clientWidth;
      const height = box.height || viewport.clientHeight;
      const key = data.name;
      if (/^(x[12]?|cx|rx|width|dx)$/.test(key)) return width / 100;
      if (/^(y[12]?|cy|ry|height|dy)$/.test(key)) return height / 100;
      return Math.hypot(width, height) / Math.SQRT2 / 100;
    };
    const parse = (s) => {
      const match = apply(regexpExec, /^\s*([+-]?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?)([a-z]*|%)\s*$/, [s]);
      if (!match || !finiteSVG(+match[1])) return null;
      const id = listIndexOf(units, match[2]);
      return id > 0 ? { n: +match[1], id } : null;
    };
    const read = (data) => parse(data.text ?? ownAttr(data.element, data.name) ?? '0') ?? { n: 0, id: 1 };
    const write = (data, n, id) => {
      const text = number(n) + units[id];
      if (data.element) svgWrite(data, text);
      else data.text = text;
    };
    const convert = (data, value, id) => {
      const factor = scale(data, id);
      if (!factor) throw new DOMException('No reference length', 'NotSupportedError');
      write(data, value / factor, id);
    };
    define(cls.prototype, {
      get unitType() { return read(recordOf(this, name)).id; },
      get value() {
        const data = recordOf(this, name);
        const { n, id } = read(data);
        return n * scale(data, id);
      },
      set value(v) {
        const data = recordOf(this, name);
        convert(data, number(v), read(data).id);
      },
      get valueInSpecifiedUnits() { return read(recordOf(this, name)).n; },
      set valueInSpecifiedUnits(v) {
        const data = recordOf(this, name);
        write(data, number(v), read(data).id);
      },
      get valueAsString() {
        const { n, id } = read(recordOf(this, name));
        return n + units[id];
      },
      set valueAsString(v) {
        const data = recordOf(this, name);
        const result = parse('' + v);
        if (!result) throw new DOMException('Invalid SVG value', 'SyntaxError');
        write(data, result.n, result.id);
      },
      newValueSpecifiedUnits(id, value) {
        need(arguments, 2);
        const data = recordOf(this, name);
        id = unit(id);
        write(data, value, id);
      },
      convertToSpecifiedUnits(to) {
        need(arguments, 1);
        const data = recordOf(this, name);
        to = unit(to);
        const { n, id } = read(data);
        convert(data, n * scale(data, id), to);
      },
    });
    return cls;
  });

  // SVG filter primitives carry a list of numbers in a single attribute.
  lazy('SVGAnimatedNumberList', (name) => illegal(name, null, 'baseVal animVal'));
  lazy('SVGNumberList', (name) => {
    const cls = illegal(name);
    define(cls.prototype, {
      get length() { return recordOf(this, name).items().length; },
      get numberOfItems() { return recordOf(this, name).items().length; },
      [iterator]: listIterator,
      getItem(i) { need(arguments, 1); return recordOf(this, name).at(i); },
      clear() { recordOf(this, name).edit('clear'); },
      initialize(t) { need(arguments, 1); return recordOf(this, name).edit('initialize', t); },
      appendItem(t) { need(arguments, 1); return recordOf(this, name).edit('insert', t, 0xffffffff); },
      insertItemBefore(t, i) { need(arguments, 2); return recordOf(this, name).edit('insert', t, i); },
      replaceItem(t, i) { need(arguments, 2); return recordOf(this, name).edit('replace', t, i); },
      removeItem(i) { need(arguments, 1); return recordOf(this, name).edit('remove', null, i); },
    });
    return cls;
  });
  const matrixNumbers = (element, readonly) => {
    let source, list = [];
    const deny = () => { throw new DOMException('read only', 'NoModificationAllowedError'); };
    const write = () => {
      source = listMap(list, (item) => recordOf(item, 'SVGNumber').value).join(' ');
      putAttr(element, 'values', source);
    };
    const make = (value) => {
      const item = makeRecord('SVGNumber', {
        get value() { return value; },
        set value(v) {
          if (readonly) deny();
          value = v;
          if (listIndexOf(items(), item) >= 0) write();
        },
      });
      return item;
    };
    const items = () => {
      const text = ownAttr(element, 'values') ?? '';
      if (text !== source) {
        source = text;
        const clean = apply(trimText, text, []);
        const parts = !clean || clean.length > 65536 ? [] : apply(split, clean, [/[\s,]+/, 1025]);
        list = parts.length > 1024 || listSome(parts, (v) => !finiteSVG(+v)) ? [] : listMap(parts, (v) => make(+v));
      }
      return list;
    };
    const at = (i) => {
      i >>>= 0;
      if (i >= items().length) throw new DOMException('no such number', 'IndexSizeError');
      return list[i];
    };
    const edit = (how, value, i) => {
      if (readonly) deny();
      i >>>= 0;
      const item = how === 'remove' ? at(i) : how === 'clear' ? null : make(recordOf(value, 'SVGNumber').value);
      items();
      if (how === 'clear' || how === 'initialize') list = item ? [item] : [];
      else if (how === 'insert') {
        if (list.length >= 1024) throw new DOMException('too many numbers', 'QuotaExceededError');
        listSplice(list, Math.min(i, list.length), 0, item);
      } else if (how === 'remove') listSplice(list, i, 1);
      else { at(i); list[i] = item; }
      write();
      return item;
    };
    return indexedView('SVGNumberList', items, { items, at, edit }, (t, i) => edit('replace', t, i));
  };
