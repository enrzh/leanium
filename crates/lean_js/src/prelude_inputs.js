  // ===== prelude_inputs.js: what <input> and <textarea> hold and select =====

  const InputDate = Date;
  const WholeNumber = BigInt;
  const { getTime, getUTCFullYear, getUTCMonth, getUTCDate, getUTCDay, setUTCFullYear } = InputDate.prototype;
  const inputTime = (date) => apply(getTime, date, []);
  const monthIndex = (date) => (apply(getUTCFullYear, date, []) - 1970) * 12 + apply(getUTCMonth, date, []);
  // Value sanitization and numbers. Made for the first control that asks.
  let cachedInputValues;
  const inputValues = () => cachedInputValues ??= (() => {
    // Times of the controls as numbers: ms since 1970, or months for months.
    const DAY = 86400000;
    const timeOfDay = (text) => {
      const m = /^([01]\d|2[0-3]):([0-5]\d)(?::([0-5]\d)(?:\.(\d{1,3}))?)?$/.exec(text);
      return m === null ? NaN : ((+m[1] * 60 + +m[2]) * 60 + +(m[3] ?? 0)) * 1000 + +(m[4] ?? '0').padEnd(3, '0');
    };
    const dayOf = (text) => {
      const m = /^(\d{4,})-(\d\d)-(\d\d)$/.exec(text);
      if (m === null || +m[1] < 1) return NaN;
      const date = new InputDate(0);
      apply(setUTCFullYear, date, [+m[1], m[2] - 1, +m[3]]);
      return apply(getUTCMonth, date, []) === m[2] - 1 && apply(getUTCDate, date, []) === +m[3] ? inputTime(date) : NaN;
    };
    const yearText = (y) => `${y}`.padStart(4, '0');
    // The fourth of January is in the first week.
    const mondayOf = (year) => {
      const day = dayOf(`${yearText(year)}-01-04`);
      return day - (apply(getUTCDay, new InputDate(day), []) + 6) % 7 * DAY;
    };
    const numbersOf = {
      __proto__: null,
      number: (text) => {
        const n = /^-?(?:\d+(?:\.\d+)?|\.\d+)(?:e[+-]?\d+)?$/i.test(text) ? +text : NaN;
        return n - n === 0 ? n : NaN;
      },
      date: dayOf,
      time: timeOfDay,
      month: (text) => {
        const m = /^(\d{4,})-(0[1-9]|1[0-2])$/.exec(text);
        return m === null || +m[1] < 1 ? NaN : (m[1] - 1970) * 12 + (m[2] - 1);
      },
      week: (text) => {
        const m = /^(\d{4,})-W(\d\d)$/.exec(text);
        if (m === null || +m[1] < 1 || +m[2] < 1) return NaN;
        const at = mondayOf(+m[1]) + (m[2] - 1) * 7 * DAY;
        return at < mondayOf(+m[1] + 1) ? at : NaN;
      },
      'datetime-local': (text) => {
        const parts = text.split(/[T ]/);
        return parts.length !== 2 ? NaN : dayOf(parts[0]) + timeOfDay(parts[1]);
      },
    };
    numbersOf.range = numbersOf.number;
    // The other way round; '' for what no text can say.
    const two = (n) => `${n}`.padStart(2, '0');
    const dateText = (ms) => {
      const date = new InputDate(ms);
      const y = apply(getUTCFullYear, date, []);
      return y >= 1 ? `${yearText(y)}-${two(apply(getUTCMonth, date, []) + 1)}-${two(apply(getUTCDate, date, []))}` : '';
    };
    // As short as it can be.
    const timeText = (ms) => {
      const t = Math.floor((ms % DAY + DAY) % DAY);
      const s = Math.floor(t / 1000) % 60;
      const rest = t % 1000;
      let text = `${two(Math.floor(t / 3600000))}:${two(Math.floor(t / 60000) % 60)}`;
      if (s !== 0 || rest !== 0) text += `:${two(s)}`;
      if (rest !== 0) text += `.${`${rest}`.padStart(3, '0').replace(/0+$/, '')}`;
      return text;
    };
    const textsOf = {
      __proto__: null,
      number: (n) => `${n}`,
      range: (n) => `${n}`,
      date: dateText,
      time: timeText,
      month: (n) => {
        n = Math.floor(n);
        const y = 1970 + Math.floor(n / 12);
        return y >= 1 && y <= 275760 ? `${yearText(y)}-${two((n % 12 + 12) % 12 + 1)}` : '';
      },
      week: (ms) => {
        // The year of a week is that of its Thursday.
        const day = apply(getUTCDay, new InputDate(ms), []);
        const thursday = Math.floor(ms / DAY) * DAY + (3 - (day + 6) % 7) * DAY;
        const y = apply(getUTCFullYear, new InputDate(thursday), []);
        if (!(y >= 1)) return '';
        return `${yearText(y)}-W${two(Math.floor((thursday - dayOf(`${yearText(y)}-01-01`)) / (7 * DAY)) + 1)}`;
      },
      'datetime-local': (ms) => {
        const day = dateText(Math.floor(ms / DAY) * DAY);
        return day === '' ? '' : `${day}T${timeText(ms)}`;
      },
    };
    // The step, what it is multiplied with, and where steps begin.
    const stepsOf = { __proto__: null, number: [1, 1, 0], range: [1, 1, 0], date: [1, DAY, 0], time: [60, 1000, 0], month: [1, 1, 0], week: [1, 7 * DAY, -259200000], 'datetime-local': [60, 1000, 0] };
    const limit = (e, type, name) => numbersOf[type]((ownAttr(e, name) ?? '').trim());
    // The size of a step, 0 for any.
    const stepOf = (e, type) => {
      const step = (ownAttr(e, 'step') ?? '').trim();
      if (/^any$/i.test(step)) return 0;
      const own = numbersOf.number(step);
      return (own > 0 ? own : stepsOf[type][0]) * stepsOf[type][1];
    };
    // Where steps begin: at `min`, else at the value of the markup.
    const baseOf = (e, type, initialText) => {
      const min = limit(e, type, 'min');
      if (!Number.isNaN(min)) return min;
      const own = numbersOf[type](initialText);
      return Number.isNaN(own) ? stepsOf[type][2] : own;
    };
    const rounded = (n) => +n.toPrecision(15);
    // A number as whole digits and a power of ten.
    const decimalOf = (n) => {
      const m = /^(-?\d+)(?:\.(\d+))?(?:e([+-]\d+))?$/.exec(`${n}`);
      const rest = m[2] ?? '';
      return { digits: WholeNumber(m[1] + rest), power: (m[3] ?? 0) - rest.length };
    };
    // Whether `n` is some steps from `base`. After many steps the rounding of a division is
    // no longer small beside one of them, so that is asked of the decimals.
    const aligned = (n, base, size) => {
      const steps = (n - base) / size;
      if (!(Math.abs(steps) > 1e6)) return Math.abs(steps - Math.round(steps)) < 1e-7;
      const a = decimalOf(n);
      const b = decimalOf(base);
      const c = decimalOf(size);
      const least = Math.min(a.power, b.power, c.power);
      const whole = (d) => d.digits * 10n ** WholeNumber(d.power - least);
      return (whole(a) - whole(b)) % whole(c) === 0n;
    };
    const strip = (text) => text.replace(/[\r\n]+/g, '');
    const trim = (text) => text.replace(/^[\t\n\f\r ]+|[\t\n\f\r ]+$/g, '');
    // What a control of this type makes of a text.
    const sanitize = (e, type, value, initialText) => {
      switch (type) {
        case 'text': case 'search': case 'tel': case 'password': return strip(value);
        case 'url': return trim(strip(value));
        case 'email':
          return ownAttr(e, 'multiple') === null ? trim(strip(value)) : listMap(strip(value).split(','), trim).join(',');
        case 'color': return rare(1).canvasColor(value, ownAttr(e, 'alpha') !== null,
          apply(toLowerCase, ownAttr(e, 'colorspace') ?? '', []) === 'display-p3');
        case 'number': case 'date': case 'month': case 'week': case 'time':
          return Number.isNaN(numbersOf[type](value)) ? '' : value;
        case 'datetime-local': {
          const n = numbersOf[type](value);
          return Number.isNaN(n) ? '' : textsOf[type](n);
        }
        case 'range': {
          let min = limit(e, type, 'min');
          let max = limit(e, type, 'max');
          if (Number.isNaN(min)) min = 0;
          if (Number.isNaN(max)) max = 100;
          if (max < min) max = min;
          const own = numbersOf.number(value);
          let n = Number.isNaN(own) ? min / 2 + max / 2 : Math.min(Math.max(own, min), max);
          const size = stepOf(e, type);
          const base = baseOf(e, type, initialText);
          if (size > 0 && !aligned(n, base, size)) {
            let near = rounded(base + Math.round(rounded((n - base) / size)) * size);
            if (near > max) near -= size;
            if (near < min) near += size;
            if (near >= min && near <= max) n = rounded(near);
          }
          return n === own ? value : `${n}`;
        }
        default: return value;
      }
    };
    const stale = () => { throw new DOMException('the control holds no number', 'InvalidStateError'); };
    // `stepUp()` with `way` 1, `stepDown()` with -1. Null if nothing changes.
    const stepped = (e, type, count, way, value, initialText) => {
      if (numbersOf[type] === undefined) stale();
      const size = stepOf(e, type);
      if (size === 0) stale();
      let min = limit(e, type, 'min');
      let max = limit(e, type, 'max');
      if (type === 'range') {
        if (Number.isNaN(min)) min = 0;
        if (Number.isNaN(max)) max = 100;
      }
      if (min > max) return null;
      const base = baseOf(e, type, initialText);
      const least = rounded(base + Math.ceil((min - base) / size - 1e-7) * size);
      const most = rounded(base + Math.floor((max - base) / size + 1e-7) * size);
      if (least > max || most < min) return null;
      let n = numbersOf[type](value);
      if (Number.isNaN(n)) n = 0;
      const before = value === '' ? NaN : n;
      if (aligned(n, base, size)) n += way * count * size;
      else n = base + (way > 0 ? Math.ceil : Math.floor)((n - base) / size) * size;
      n = rounded(n);
      if (n < min) n = least;
      if (n > max) n = most;
      if (way > 0 ? n < before : n > before) return null;
      // A date can be out of what a text can say.
      return n - n === 0 ? textsOf[type](n) || null : null;
    };
    return { numbersOf, textsOf, limit, stepOf, baseOf, aligned, sanitize, stepped };
  })();

  // Only edits by the user participate in length validation.
  const userEdited = new WeakSet();

  // The accessors `value` and `checked` of the elements by their local names. Methods of the
  // prelude go by these: libraries give an element a `value` of its own to see what script puts
  // there, and what a method does is no such thing.
  const ownAccess = { __proto__: null };
  const accessTo = (e, key) => ownAccess[apply(localNameOf, e, [])]?.[key];
  const readControl = (e, key) => {
    const access = accessTo(e, key);
    return access === undefined ? e[key] : apply(access.get, e, []);
  };
  const writeControl = (e, key, value) => {
    const access = accessTo(e, key);
    if (access === undefined) e[key] = value;
    else apply(access.set, e, [value]);
  };

  // ----- the selection -----

  // [start, end, direction] of the controls where it was moved.
  const selections = new WeakMap();
  // After a reset nothing is of the user, see also `bridge.js`.
  internals.forgetEdits = (form) => {
    for (const e of each(controlsOf(form))) {
      userEdited.delete(e);
      selections.delete(e);
      internals.restoreControl(e);
    }
  };
  const inputAttributeChanged = (element, name) => {
    const type = apply(toLowerCase, ownAttr(element, 'type') ?? 'text', []);
    if (name === 'type') {
      switch (type) {
        case 'hidden': case 'email': case 'number': case 'date': case 'time':
        case 'datetime-local': case 'month': case 'week': case 'range': case 'color':
        case 'checkbox': case 'radio': case 'file': case 'submit': case 'image':
        case 'reset': case 'button': selections.delete(element);
      }
    }
    const current = native.currentValue(element, true);
    if (current === null) return;
    if (name !== 'type' && type !== 'range' && type !== 'color' && type !== 'email') return;
    const clean = inputValues().sanitize(element, type, current, ownAttr(element, 'value') ?? '');
    if (clean !== current) native.setCurrentValue(element, clean);
  };
  const lineTypes = { __proto__: null, text: true, search: true, url: true, tel: true, password: true };
  const selectable = (e) => e.localName === 'textarea' || lineTypes[e.type] === true;
  const selectionOf = (e) => {
    const found = selections.get(e);
    if (found === undefined) return [0, 0, 'none'];
    const most = readControl(e, 'value').length;
    return [Math.min(found[0], most), Math.min(found[1], most), found[2]];
  };
  const selected = (e) => later(() => dispatch(e, new Event('select', { bubbles: true }), true));
  // Moves it and returns whether that is a change.
  const moveSelection = (e, start, end, direction, old = selectionOf(e)) => {
    selections.set(e, [start, end, direction]);
    return old[0] !== start || old[1] !== end || old[2] !== direction;
  };
  const choose = (e, start, end, direction, previous) => {
    const most = readControl(e, 'value').length;
    end = Math.min(end >>> 0, most);
    start = Math.min(start >>> 0, end);
    direction = direction === 'forward' || direction === 'backward' ? `${direction}` : 'none';
    if (moveSelection(e, start, end, direction, previous)) selected(e);
    tellHost('select', start, end, e);
  };
  // Script has given the control another value: the caret is at its end.
  const caretToEnd = (e) => {
    if (!selectable(e)) return;
    const at = readControl(e, 'value').length;
    selections.set(e, [at, at, 'none']);
    if (native.focused(0) === e) tellHost('select', at, at, e);
  };
  // The user has moved it, see `bridge.js`.
  internals.setCaret = (e, start, end) => {
    if (selectable(e) && moveSelection(e, start, end, 'none') && start !== end) selected(e);
  };
  const needSelectable = (e) => {
    if (!selectable(e)) throw new DOMException('the control has no selection', 'InvalidStateError');
  };
  const textControl = {
    select() {
      if (this.localName === 'input'
        && !/^(?:text|search|url|tel|password|email|number|date|month|week|time|datetime-local|color|file)$/.test(this.type)) return;
      choose(this, 0, readControl(this, 'value').length, 'none');
    },
    setSelectionRange(start, end, direction = undefined) {
      need(arguments, 2);
      needSelectable(this);
      choose(this, start >>> 0, end >>> 0, `${direction}`);
    },
    get selectionStart() { return selectable(this) ? selectionOf(this)[0] : null; },
    set selectionStart(v) {
      needSelectable(this);
      const now = selectionOf(this);
      const start = v >>> 0;
      choose(this, start, Math.max(now[1], start), now[2]);
    },
    get selectionEnd() { return selectable(this) ? selectionOf(this)[1] : null; },
    set selectionEnd(v) {
      needSelectable(this);
      const now = selectionOf(this);
      choose(this, now[0], v, now[2]);
    },
    get selectionDirection() { return selectable(this) ? selectionOf(this)[2] : null; },
    set selectionDirection(v) {
      needSelectable(this);
      const now = selectionOf(this);
      choose(this, now[0], now[1], `${v}`);
    },
    setRangeText(replacement, start = undefined, end = undefined, mode = 'preserve') {
      need(arguments, 1);
      const text = `${replacement}`;
      needSelectable(this);
      const now = selectionOf(this);
      let from = now[0];
      let to = now[1];
      if (arguments.length > 1) {
        need(arguments, 3);
        from = start >>> 0;
        to = end >>> 0;
      }
      mode = `${mode}`;
      if (mode !== 'select' && mode !== 'start' && mode !== 'end' && mode !== 'preserve') throw new TypeError('there is no such selection mode');
      if (from > to) throw new DOMException('the start is after the end', 'IndexSizeError');
      const old = readControl(this, 'value');
      from = Math.min(from, old.length);
      to = Math.min(to, old.length);
      writeControl(this, 'value', apply(cut, old, [0, from]) + text + apply(cut, old, [to]));
      const newEnd = from + text.length;
      let first = now[0];
      let last = now[1];
      if (mode === 'select') {
        first = from;
        last = newEnd;
      } else if (mode === 'start') first = last = from;
      else if (mode === 'end') first = last = newEnd;
      else {
        const delta = text.length - (to - from);
        if (first > to) first += delta;
        else if (first > from) first = from;
        if (last > to) last += delta;
        else if (last > from) last = newEnd;
      }
      // The selection was there before the value changed.
      choose(this, first, last, 'none', now);
    },
  };

  // ----- indeterminate -----

  const mixedControls = new WeakSet();
  internals.isMixed = (e) => mixedControls.has(e);
  // The browser keeps it too: for `:indeterminate` and to draw it.
  internals.setMixed = (e, on, told = false) => {
    on = !!on;
    if (mixedControls.has(e) === on) return;
    if (on) mixedControls.add(e);
    else mixedControls.delete(e);
    if (!told) tellHost('indeterminate', on ? '1' : '0', e);
  };

