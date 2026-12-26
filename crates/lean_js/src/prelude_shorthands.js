  // ===== prelude_shorthands.js: the box and `place-*` shorthands of `element.style` =====
  // A declaration block keeps the longhands of these and shows them as one where
  // it can. Other shorthands stay as they are written.
  // Only function declarations here: prelude_dom.js, which comes before, uses them.

  // The longhands of a shorthand in the order of its value, or `null`.
  function longhandsOf(name) {
    if (/^(?:margin|padding|scroll-margin|scroll-padding)$/.test(name)) return [`${name}-top`, `${name}-right`, `${name}-bottom`, `${name}-left`];
    if (/^(?:margin|padding|inset|scroll-margin|scroll-padding)-(?:block|inline)$/.test(name)) return [`${name}-start`, `${name}-end`];
    if (/^border-(?:width|style|color)$/.test(name)) {
      const end = name.slice(6);
      return [`border-top${end}`, `border-right${end}`, `border-bottom${end}`, `border-left${end}`];
    }
    if (/^place-(?:content|items|self)$/.test(name)) return [`align-${name.slice(6)}`, `justify-${name.slice(6)}`];
    switch (name) {
      case 'inset': return ['top', 'right', 'bottom', 'left'];
      case 'gap': return ['row-gap', 'column-gap'];
      case 'overflow': return ['overflow-x', 'overflow-y'];
      case 'overscroll-behavior': return ['overscroll-behavior-x', 'overscroll-behavior-y'];
    }
    return null;
  }

  // The shorthand of the table above that has `name` as a longhand, or `null`.
  function shorthandOver(name) {
    let m = /^(margin|padding|scroll-margin|scroll-padding)-(?:top|right|bottom|left)$/.exec(name);
    if (m) return m[1];
    m = /^((?:margin|padding|inset|scroll-margin|scroll-padding)-(?:block|inline))-(?:start|end)$/.exec(name);
    if (m) return m[1];
    m = /^border-(?:top|right|bottom|left)-(width|style|color)$/.exec(name);
    if (m) return `border-${m[1]}`;
    m = /^(?:align|justify)-(content|items|self)$/.exec(name);
    if (m) return `place-${m[1]}`;
    if (name === 'top' || name === 'right' || name === 'bottom' || name === 'left') return 'inset';
    if (name === 'row-gap' || name === 'column-gap') return 'gap';
    m = /^(overflow|overscroll-behavior)-[xy]$/.exec(name);
    return m ? m[1] : null;
  }

  // The value of each longhand, or `null` if the value has to stay whole.
  function splitShorthand(name, value, names, check) {
    if (/(?:var|env|attr)\(/i.test(value)) return null;
    const words = listFilter(splitCss(value.replace(/[\t\n\r\f]+/g, ' '), ' '), (w) => w !== '');
    const wide = /^(?:inherit|initial|unset|revert|revert-layer)$/i;
    let parts = words;
    const place = name.startsWith('place-');
    if (words.length > 1 && listSome(words, (w) => wide.test(w))) return null;
    if (place && words.length > 1) {
      // `safe center`, `last baseline` and `legacy left` are one value each.
      parts = [];
      for (let i = 0; i < words.length; i++) {
        const word = words[i];
        const next = words[i + 1] ?? '';
        if (/^(?:first|last|safe|unsafe)$/i.test(word) && next) listPush(parts, `${word} ${words[++i]}`);
        else if (/^legacy$/i.test(word) && /^(?:left|right|center)$/i.test(next)) listPush(parts, `${word} ${words[++i]}`);
        else if (/^(?:left|right|center)$/i.test(word) && /^legacy$/i.test(next)) listPush(parts, `${words[++i]} ${word}`);
        else listPush(parts, word);
      }
    }
    const n = parts.length;
    if (n < 1 || n > names.length) return null;
    if (names.length === 2) parts = [parts[0], parts[1] ?? parts[0]];
    else parts = [parts[0], parts[1] ?? parts[0], parts[2] ?? parts[0], parts[3] ?? parts[1] ?? parts[0]];
    if (place) {
      parts = listMap(parts, (v) => v.replace(/^first +baseline$/i, 'baseline'));
      if (name === 'place-content' && n === 1 && /baseline$/i.test(parts[0])) parts[1] = 'start';
    }
    const out = [];
    for (let i = 0; i < parts.length; i++) {
      const one = check(names[i], parts[i]);
      if (one === undefined) return null;
      listPush(out, one);
    }
    return out;
  }

  // The shorthand value of the longhands in `map` and their priority, or `null`.
  function joinShorthand(map, name, names, check) {
    const values = [];
    let priority;
    for (let i = 0; i < names.length; i++) {
      const one = map.get(names[i]);
      if (one === undefined || (priority !== undefined && one[1] !== priority)) return null;
      priority = one[1];
      listPush(values, one[0]);
    }
    const whole = listEvery(values, (v) => v === values[0]);
    let text;
    if (listSome(values, (v) => /(?:var|env|attr)\(/i.test(v) || /^(?:inherit|initial|unset|revert|revert-layer)$/.test(v))) {
      if (!whole) return null;
      text = values[0];
    } else {
      let count = values.length;
      if (count === 4) {
        if (values[3] === values[1]) {
          count = 3;
          if (values[2] === values[0]) count = values[1] === values[0] ? 1 : 2;
        }
      } else if (whole) count = 1;
      text = listSlice(values, 0, count).join(' ');
    }
    // What the engine would not read back stays in longhands.
    return check(name, text) === undefined ? null : [text, priority];
  }

  // Declarations as they were written, with the shorthands of the table above
  // as their longhands.
  function expandShorthands(map, check) {
    let any = false;
    for (const name of each(map.keys())) any ||= longhandsOf(name) !== null;
    if (!any) return map;
    const out = new Map();
    const put = (name, value, priority) => {
      if (priority === '' && out.get(name)?.[1]) return;
      out.delete(name);
      out.set(name, [value, priority]);
    };
    for (const { 0: name, 1: { 0: value, 1: priority } } of each(map)) {
      const names = longhandsOf(name);
      const parts = names && splitShorthand(name, value, names, check);
      if (parts) for (let i = 0; i < names.length; i++) put(names[i], parts[i], priority);
      else {
        if (names) for (const long of each(names)) if (priority !== '' || !out.get(long)?.[1]) out.delete(long);
        put(name, value, priority);
      }
    }
    return out;
  }

  // `cssText`: longhands that make up a shorthand are written as one.
  function formatStyle(map, check) {
    const done = new Set();
    const out = new Map();
    for (const { 0: name, 1: one } of each(map)) {
      if (done.has(name)) continue;
      const over = shorthandOver(name);
      const names = over && longhandsOf(over);
      const joined = names && joinShorthand(map, over, names, check);
      if (joined) {
        for (const long of each(names)) done.add(long);
        out.set(over, joined);
      } else out.set(name, one);
    }
    return formatDeclarations(out);
  }
