  // ===== prelude_shorthands.js: the shorthands of `element.style` =====
  // A declaration block keeps the longhands of a shorthand and shows them as one
  // where it can (CSSOM, 6.7.2). Shorthands that cannot be taken apart here stay
  // as they are written.
  // Only function declarations here: prelude_dom.js, which comes before, uses them.
  //
  // An entry of a block is `[value, priority, from]`. `from` is the declaration
  // of a shorthand that it came with, `{ name, value, text, whole }`, the same
  // object for all of its longhands. If `whole`, only the shorthand says what
  // they are: it has a `var()` in it, is the name of a system font, or is `all`.
  // Then it is written before what overrides it.

  function isWide(value) {
    return /^(?:inherit|initial|unset|revert|revert-layer|revert-rule)$/i.test(value);
  }

  // Name -> `{ names, kind, initial }`: the longhands in the order of the value,
  // what they are when the value does not have them, and how values are read.
  // `over` has the shorthands of a longhand, those with the most first.
  function shorthands() {
    if (shorthands.table) return shorthands.table;
    const table = new Map();
    const over = new Map();
    const add = (name, kind, names, initial = '') => {
      names = names.split(' ');
      table.set(name, { names, kind, initial: initial.split('|') });
      for (const long of each(names)) {
        if (!over.has(long)) over.set(long, []);
        listPush(over.get(long), name);
      }
    };
    const four = (from, to = '') => listMap(['top', 'right', 'bottom', 'left'], (side) => from + side + to).join(' ');
    const line = (name) => `${name}-width ${name}-style ${name}-color`;
    const LINE = 'medium|none|currentcolor';
    const image = (name) => `${name}-source ${name}-slice ${name}-width ${name}-outset ${name}-repeat`;
    const template = 'grid-template-rows grid-template-columns grid-template-areas';
    const variants = 'font-variant-numeric font-variant-east-asian font-variant-position font-variant-emoji';
    // `font-variant-caps` has another place in `font`.
    add('font', 'font', `font-style font-variant-caps font-weight font-stretch font-size line-height font-family font-variant-ligatures font-variant-alternates ${variants}`
      + ' font-kerning font-feature-settings font-variation-settings font-size-adjust font-language-override font-optical-sizing',
    'normal|normal|normal|normal|medium|normal|serif|normal|normal|normal|normal|normal|normal|auto|normal|normal|none|normal|auto');
    add('border', 'line', `${listMap(['top', 'right', 'bottom', 'left'], (side) => line(`border-${side}`)).join(' ')} ${image('border-image')}`,
      `${LINE}|${LINE}|${LINE}|${LINE}|none|100%|1|0|stretch`);
    add('animation', 'layers', 'animation-duration animation-timing-function animation-delay animation-iteration-count animation-direction'
      + ' animation-fill-mode animation-play-state animation-name animation-composition animation-timeline animation-range-start animation-range-end',
    '0s|ease|0s|1|normal|none|running|none|replace|auto|normal|normal');
    add('scroll-timeline', 'layers', 'scroll-timeline-name scroll-timeline-axis', 'none|block');
    add('view-timeline', 'layers', 'view-timeline-name view-timeline-axis view-timeline-inset', 'none|block|auto');
    add('background', 'layers', 'background-image background-position-x background-position-y background-size background-repeat'
      + ' background-attachment background-origin background-clip background-color', 'none|0%|0%|auto|repeat|scroll|padding-box|border-box|transparent');
    add('mask', 'layers', 'mask-image mask-position mask-size mask-repeat mask-origin mask-clip mask-composite', 'none|0% 0%|auto|repeat|border-box|border-box|add');
    for (const axis of each(['block', 'inline'])) {
      add(`border-${axis}`, 'line', `${line(`border-${axis}-start`)} ${line(`border-${axis}-end`)}`, `${LINE}|${LINE}`);
    }
    add('grid', 'grid', `${template} grid-auto-rows grid-auto-columns grid-auto-flow`, 'none|none|none|auto|auto|row');
    add('font-variant', 'words', `font-variant-ligatures font-variant-caps font-variant-alternates ${variants}`, 'normal|normal|normal|normal|normal|normal|normal');
    add('mask-border', 'image', `${image('mask-border')} mask-border-mode`, 'none|0|auto|0|stretch|alpha');
    add('border-image', 'image', image('border-image'), 'none|100%|1|0|stretch');
    add('transition', 'layers', 'transition-property transition-duration transition-timing-function transition-delay transition-behavior', 'all|0s|ease|0s|normal');
    add('offset', 'offset', 'offset-position offset-path offset-distance offset-rotate offset-anchor', 'normal|none|0px|auto|auto');
    for (const kind of each(['width', 'style', 'color'])) add(`border-${kind}`, 'sides', four('border-', `-${kind}`));
    for (const name of each(['margin', 'padding', 'scroll-margin', 'scroll-padding'])) add(name, 'sides', four(`${name}-`));
    add('inset', 'sides', 'top right bottom left');
    add('border-radius', 'radius', 'border-top-left-radius border-top-right-radius border-bottom-right-radius border-bottom-left-radius');
    add('grid-area', 'lines', 'grid-row-start grid-column-start grid-row-end grid-column-end');
    add('text-decoration', 'any', 'text-decoration-line text-decoration-thickness text-decoration-style text-decoration-color', 'none|auto|solid|currentcolor');
    for (const name of each(['top', 'right', 'bottom', 'left', 'block-start', 'block-end', 'inline-start', 'inline-end'])) add(`border-${name}`, 'line', line(`border-${name}`), LINE);
    add('outline', 'line', line('outline'), LINE);
    add('column-rule', 'line', line('column-rule'), LINE);
    add('grid-template', 'grid', template, 'none|none|none');
    add('flex', 'flex', 'flex-grow flex-shrink flex-basis');
    add('list-style', 'any', 'list-style-position list-style-image list-style-type', 'outside|none|disc');
    add('line-clamp', 'clamp', 'max-lines block-ellipsis continue');
    add('font-synthesis', 'synthesis', 'font-synthesis-weight font-synthesis-style font-synthesis-small-caps');
    for (const axis of each(['block', 'inline'])) {
      for (const name of each(['margin', 'padding', 'inset', 'scroll-margin', 'scroll-padding'])) add(`${name}-${axis}`, 'sides', `${name}-${axis}-start ${name}-${axis}-end`);
      for (const kind of each(['width', 'style', 'color'])) add(`border-${axis}-${kind}`, 'sides', `border-${axis}-start-${kind} border-${axis}-end-${kind}`);
    }
    for (const kind of each(['content', 'items', 'self'])) add(`place-${kind}`, 'place', `align-${kind} justify-${kind}`);
    add('gap', 'sides', 'row-gap column-gap');
    add('overflow', 'sides', 'overflow-x overflow-y');
    add('overscroll-behavior', 'sides', 'overscroll-behavior-x overscroll-behavior-y');
    add('contain-intrinsic-size', 'sizes', 'contain-intrinsic-width contain-intrinsic-height');
    add('background-position', 'position', 'background-position-x background-position-y');
    for (const axis of each(['row', 'column'])) add(`grid-${axis}`, 'lines', `grid-${axis}-start grid-${axis}-end`);
    add('flex-flow', 'any', 'flex-direction flex-wrap', 'row|nowrap');
    add('columns', 'any', 'column-width column-count', 'auto|auto');
    add('container', 'container', 'container-name container-type');
    add('text-emphasis', 'any', 'text-emphasis-style text-emphasis-color', 'none|currentcolor');
    add('-webkit-text-stroke', 'any', '-webkit-text-stroke-width -webkit-text-stroke-color', '0px|currentcolor');
    add('text-wrap', 'any', 'text-wrap-mode text-wrap-style', 'wrap|auto');
    add('white-space', 'space', 'white-space-collapse text-wrap-mode', 'collapse|wrap');
    add('text-box', 'any', 'text-box-trim text-box-edge', 'trim-both|auto');
    add('position-try', 'any', 'position-try-order position-try-fallbacks', 'normal|none');
    add('animation-range', 'range', 'animation-range-start animation-range-end');
    // It is shown as `line-clamp`.
    table.set('-webkit-line-clamp', { names: table.get('line-clamp').names, kind: 'clamp', initial: [] });
    shorthands.over = over;
    return shorthands.table = table;
  }

  // The longhands of a shorthand, or `null`.
  function longhandsOf(name) {
    if (name === 'all') {
      return longhandsOf.all ??= listFilter(cssNames(), (long) => long[0] !== '-' && long !== 'direction' && long !== 'unicode-bidi' && !shorthand.test(long));
    }
    return shorthands().get(name)?.names ?? null;
  }

  // The name under which a block keeps a property that has several.
  function ownName(name) {
    switch (name) {
      case 'word-wrap': return 'overflow-wrap';
      case 'font-width': return 'font-stretch';
      case 'color-adjust': return 'print-color-adjust';
      case 'grid-gap': case 'grid-row-gap': case 'grid-column-gap': return name.slice(5);
      case 'page-break-before': case 'page-break-after': case 'page-break-inside': return name.slice(5);
    }
    if (!name.startsWith('-webkit-')) return name;
    const m = /^-webkit-(margin|padding)-(start|end)$/.exec(name);
    if (m) return `${m[1]}-inline-${m[2]}`;
    if (name.startsWith('-webkit-column-break-')) return name.slice(15);
    // The others with this prefix are properties of their own.
    return /^-webkit-(?:text-(?:fill|stroke|security)|line-clamp|tap-|font-smoothing|box-(?!shadow|sizing|decoration)|overflow-scrolling|user-drag|touch-callout|locale|rtl-)/.test(name)
      ? name : name.slice(8);
  }

  function cssWords(value) {
    return listFilter(splitCss(value.replace(/[\t\n\r\f]+/g, ' '), ' '), (word) => word !== '');
  }

  // The longhands of a value that the property takes, as entries of a block that
  // still need a priority: `{ values, from }`. `null` if it has to stay whole.
  // Pages set the same few over and over, so they are kept.
  function splitShorthand(name, value, check) {
    const kept = splitShorthand.kept ??= new Map();
    const key = `${name}:${value}`;
    let parts = kept.get(key);
    if (parts !== undefined) return parts;
    const names = longhandsOf(name);
    const from = { name, value, text: undefined, whole: false };
    let values;
    if (/(?:var|env|attr|if)\(/i.test(value)
      || name === 'font' && /^(?:caption|icon|menu|message-box|small-caption|status-bar)$/i.test(value)) {
      from.whole = true;
      values = listMap(names, () => '');
    } else if (isWide(value)) {
      from.whole = name === 'all';
      from.text = value;
      values = listMap(names, () => value);
    } else {
      values = name === 'all' ? null : splitValue(name, value, names, check);
      // What the longhands do not take would be lost.
      for (let i = 0; values !== null && i < names.length; i++) {
        const one = check(names[i], values[i]);
        if (one === undefined) values = null;
        else values[i] = one;
      }
    }
    parts = values && { values, from };
    if (key.length <= 200) {
      if (kept.size >= 100) kept.clear();
      kept.set(copied(key), parts);
    }
    return parts;
  }

  // `value` as a list with one for each of `names`, or `null`.
  function splitValue(name, value, names, check) {
    const { kind, initial } = shorthands().get(name);
    const rows = kind === 'layers' || kind === 'range' || kind === 'position' ? splitCss(value, ',') : [value];
    if (rows.length === 0 || rows.length > 256) return null;
    if (rows.length === 1) return splitRow(name, kind, rows[0], names, initial, check);
    const columns = listMap(names, () => []);
    for (let i = 0; i < rows.length; i++) {
      const row = splitRow(name, kind, rows[i], names, initial, check);
      if (row === null) return null;
      for (let k = 0; k < names.length; k++) {
        // These have one value for all layers.
        if (kind === 'layers' && isSingle(names[k])) columns[k] = [row[k]];
        else listPush(columns[k], row[k]);
      }
    }
    return listMap(columns, (column) => column.join(', '));
  }

  function isSingle(long) {
    return long === 'background-color' || long === 'animation-composition' || long === 'animation-timeline' || long.startsWith('animation-range');
  }

  // Gives the words to the first of `slots` that takes them, each once: the
  // place in `out`, the property, and how many words it may have.
  function giveWords(words, slots, out, check) {
    const taken = new Set();
    for (let i = 0; i < words.length;) {
      let found = 0;
      for (let k = 0; found === 0 && k < slots.length; k++) {
        const { 0: at, 1: long, 2: most } = slots[k];
        if (taken.has(at)) continue;
        for (let n = words.length - i < most ? words.length - i : most; found === 0 && n > 0; n--) {
          const one = check(long, listSlice(words, i, i + n).join(' '));
          if (one === undefined || isWide(one)) continue;
          out[at] = one;
          taken.add(at);
          found = n;
        }
      }
      if (found === 0) return null;
      i += found;
    }
    return taken;
  }

  // So many words a longhand may have in its shorthand.
  function mostWords(long) {
    if (/(?:-line|-position|-slice|-origin)$/.test(long)) return 5;
    return /(?:-repeat|-style|-edge|-rotate|-count|timeline-inset)$/.test(long) ? 2 : 1;
  }

  function splitRow(name, kind, value, names, initial, check) {
    const out = listSlice(initial);
    const slash = listMap(splitCss(value, '/'), (part) => cssWords(part));
    const words = slash[0] ?? [];
    const slots = (from, to) => {
      const all = [];
      for (let i = from; i < to; i++) listPush(all, [i, names[i], mostWords(names[i])]);
      return all;
    };
    if (words.length === 0 || words.length > 1000 || slash.length > 4) return null;
    switch (kind) {
      case 'sides':
        if (words.length > names.length || slash.length > 1) return null;
        return sidesOf(words, names.length);
      case 'place': return splitPlaces(name, words);
      case 'radius': {
        const x = sidesOf(words, 4);
        const y = slash.length > 1 ? sidesOf(slash[1], 4) : x;
        return listMap(x, (one, i) => (one === y[i] ? one : `${one} ${y[i]}`));
      }
      // Always written with all three.
      case 'flex': return words.length === 3 ? words : null;
      case 'container': return [words.join(' '), slash[1]?.join(' ') ?? 'normal'];
      case 'sizes': {
        const x = listSlice(words, 0, words[0] === 'auto' ? 2 : 1).join(' ');
        return [x, words[0] === 'auto' ? listSlice(words, 2).join(' ') || x : words[1] ?? x];
      }
      case 'lines': {
        const lines = listMap(slash, (line) => line.join(' '));
        // One that is left out repeats a name.
        const implied = (line) => (/^(?:span|auto)$|[\s(]|^[+-]?\.?\d/i.test(line) ? 'auto' : line);
        const start = lines[0];
        if (names.length === 2) return [start, lines[1] ?? implied(start)];
        const column = lines[1] ?? implied(start);
        return [start, column, lines[2] ?? implied(start), lines[3] ?? implied(column)];
      }
      case 'grid': return splitGrid(slash, out);
      case 'clamp': return splitClamp(name, words);
      case 'synthesis': {
        if (listIndexOf(words, 'position') >= 0) return null;
        return listMap(['weight', 'style', 'small-caps'], (word) => (listIndexOf(words, word) >= 0 ? 'auto' : 'none'));
      }
      case 'space': {
        switch (value.trim()) {
          case 'normal': return out;
          case 'pre': return ['preserve', 'nowrap'];
          case 'pre-wrap': return ['preserve', 'wrap'];
          case 'pre-line': return ['preserve-breaks', 'wrap'];
        }
        for (const word of each(words)) out[/^(?:no)?wrap$/.test(word) ? 1 : 0] = word;
        return out;
      }
      case 'range': {
        const edge = (list) => (list.length > 1 && /^[a-z-]+$/i.test(list[0]) && /[\d(]/.test(list[1]) ? 2 : 1);
        const n = edge(words);
        const end = listSlice(words, n).join(' ');
        return [listSlice(words, 0, n).join(' '), end || (/^[a-z-]+$/i.test(words[0]) ? words[0] : 'normal')];
      }
      case 'position': return splitPosition(words);
      case 'words': return splitVariant(words, names, out, check);
      case 'font': return splitFont(slash, out, check);
      case 'offset': {
        if (slash.length > 1) out[4] = slash[1].join(' ');
        // What comes after the path is no position.
        const path = listFindIndex(words, (word) => check('offset-path', word) !== undefined);
        const place = path < 0 ? words : listSlice(words, 0, path);
        if (place.length > 0) out[0] = place.join(' ');
        if (path < 0) return out;
        out[1] = words[path];
        return giveWords(listSlice(words, path + 1), slots(2, 4), out, check) && out;
      }
      case 'image': {
        let rest = listSlice(words);
        // What follows a slash starts with a width or an outset.
        for (let i = 1; i < slash.length; i++) {
          let n = slash[i].length;
          while (n > 0 && check(names[i + 1], listSlice(slash[i], 0, n).join(' ')) === undefined) n--;
          if (n > 0) out[i + 1] = listSlice(slash[i], 0, n).join(' ');
          rest = listConcat(rest, listSlice(slash[i], n));
        }
        const all = slots(0, names.length);
        return giveWords(rest, listFilter(all, ({ 0: at }) => at !== 2 && at !== 3), out, check) && out;
      }
      case 'line': {
        if (slash.length > 1 || giveWords(words, slots(0, 3), out, check) === null) return null;
        for (let i = 3; i < names.length && i < 12; i++) out[i] = out[i % 3];
        return out;
      }
      case 'layers': return name === 'background' || name === 'mask' ? splitLayer(name, slash, out, check) : splitMotion(name, words, slots, out, check);
    }
    // `any`: words in any order.
    if (slash.length > 1) return null;
    if (name === 'text-box' && value.trim() === 'normal') return ['none', 'auto'];
    if (name === 'position-try' && words.length > 1 && check('position-try-order', words[0]) !== undefined) return [words[0], listSlice(words, 1).join(' ')];
    if (name === 'position-try') return ['normal', words.join(' ')];
    if (name === 'list-style') {
      // `none` is for the type and the image, whichever is not there.
      const others = listFilter(words, (word) => word !== 'none');
      const taken = giveWords(others, slots(0, 3), out, check);
      if (taken !== null && others.length < words.length && !taken.has(2)) out[2] = 'none';
      return taken && out;
    }
    return giveWords(words, slots(0, names.length), out, check) && out;
  }

  // One, two or four values from fewer.
  function sidesOf(list, n) {
    if (n === 2) return [list[0], list[1] ?? list[0]];
    return [list[0], list[1] ?? list[0], list[2] ?? list[0], list[3] ?? list[1] ?? list[0]];
  }

  function splitPlaces(name, words) {
    // `safe center`, `last baseline` and `legacy left` are one value each. `legacy` is for
    // `justify-items` alone, so in `center legacy` the first word is the other half.
    const parts = [];
    for (let i = 0; i < words.length; i++) {
      const word = words[i];
      const next = words[i + 1] ?? '';
      if (/^(?:first|last|safe|unsafe)$/i.test(word) && next) listPush(parts, `${word} ${words[++i]}`);
      else if (/^legacy$/i.test(word) && /^(?:left|right|center)$/i.test(next)) listPush(parts, `${word} ${words[++i]}`);
      else if (parts.length > 0 && /^(?:left|right|center)$/i.test(word) && /^legacy$/i.test(next)) listPush(parts, `${words[++i]} ${word}`);
      else listPush(parts, word);
    }
    if (parts.length > 2) return null;
    const one = parts[0].replace(/^first +baseline$/i, 'baseline');
    const two = parts[1]?.replace(/^first +baseline$/i, 'baseline');
    return [one, two ?? (name === 'place-content' && /baseline$/i.test(one) ? 'start' : one)];
  }

  // One layer of a position as its two axes.
  function splitPosition(words) {
    const parts = [];
    for (let i = 0; i < words.length; i++) {
      const has = /^(?:left|right|top|bottom)$/.test(words[i]) && words.length > 2 && i + 1 < words.length && !/^[a-z]+$/.test(words[i + 1]);
      listPush(parts, has ? `${words[i]} ${words[++i]}` : words[i]);
    }
    if (parts.length > 2) return null;
    const { 0: one, 1: two = 'center' } = parts;
    return /^(?:top|bottom)/.test(one) || /^(?:left|right)/.test(two) ? [two, one] : [one, two];
  }

  function splitLayer(name, slash, out, check) {
    const isMask = name === 'mask';
    let words = slash[0];
    if (slash.length > 2) return null;
    if (slash.length === 2) {
      const { 1: tail } = slash;
      let n = tail.length < 2 ? tail.length : 2;
      while (n > 0 && check(`${name}-size`, listSlice(tail, 0, n).join(' ')) === undefined) n--;
      if (n === 0) return null;
      out[isMask ? 2 : 3] = listSlice(tail, 0, n).join(' ');
      words = listConcat(words, listSlice(tail, n));
    }
    const at = isMask ? 3 : 4;
    const slots = [[0, `${name}-image`, 1], [1, `${name}-position`, 4], [at, `${name}-repeat`, 2]];
    listAdd(slots, ...each(isMask
      ? [[4, 'mask-origin', 1], [5, 'mask-clip', 1], [6, 'mask-composite', 1]]
      : [[5, 'background-attachment', 1], [6, 'background-origin', 1], [7, 'background-clip', 1], [8, 'background-color', 1]]));
    const taken = giveWords(words, slots, out, check);
    if (taken === null) return null;
    const box = isMask ? 4 : 6;
    if (taken.has(box) && !taken.has(box + 1)) out[box + 1] = out[box];
    if (!isMask && taken.has(1)) {
      const axes = splitPosition(cssWords(out[1]));
      if (axes === null) return null;
      out[1] = axes[0];
      out[2] = axes[1];
    }
    return out;
  }

  function splitMotion(name, words, slots, out, check) {
    if (name === 'animation') return giveWords(words, slots(0, 8), out, check) && out;
    // A name can be anything, so it is asked last.
    const all = slots(1, 5);
    listPush(all, [0, 'transition-property', 1]);
    return giveWords(words, all, out, check) && out;
  }

  function splitVariant(words, names, out, check) {
    if (words[0] === 'normal') return out;
    for (const word of each(words)) {
      const at = listFindIndex(names, (long) => check(long, word) !== undefined);
      if (at < 0) return null;
      out[at] = out[at] === 'normal' ? word : `${out[at]} ${word}`;
    }
    return out;
  }

  function splitFont(slash, out, check) {
    const words = slash[0];
    const slots = [[0, 'font-style', 2], [1, 'font-variant-caps', 1], [2, 'font-weight', 1], [3, 'font-stretch', 1]];
    let i = 0;
    for (;;) {
      const word = words[i];
      if (word === undefined) return null;
      if (word === 'normal') { i++; continue; }
      // `75%` is a size here, and only an angle belongs to `oblique`.
      const slot = /%$/.test(word) ? undefined : listFind(slots, ({ 0: at, 1: long }) => out[at] === 'normal' && check(long, word) !== undefined);
      if (slot === undefined) break;
      const two = word === 'oblique' && words.length > i + 1 ? check('font-style', `${word} ${words[i + 1]}`) : undefined;
      out[slot[0]] = two ?? word;
      i += two === undefined ? 1 : 2;
    }
    out[4] = words[i];
    let family = listSlice(words, i + 1);
    if (slash.length > 1) {
      out[5] = slash[1][0];
      family = listSlice(slash[1], 1);
    }
    if (family.length === 0 || slash.length > 2) return null;
    out[6] = family.join(' ');
    return out;
  }

  function splitClamp(name, words) {
    if (words[0] === 'none') return ['auto', 'no-ellipsis', 'normal'];
    if (name !== 'line-clamp') return [words[0], 'ellipsis', '-webkit-legacy'];
    const count = listFind(words, (word) => /^[+]?\d|\(/.test(word));
    const has = (word) => listIndexOf(words, word) >= 0;
    const text = listFind(words, (word) => /^["']/.test(word));
    return [
      count === undefined ? 'auto' : has('auto') ? `${count} auto` : count,
      has('no-ellipsis') ? 'no-ellipsis' : text ?? 'ellipsis',
      has('-webkit-legacy') ? '-webkit-legacy' : 'collapse',
    ];
  }

  function splitGrid(slash, out) {
    if (slash.length > 2) return null;
    for (let i = 0; i < slash.length; i++) {
      const words = slash[i];
      if (listIndexOf(words, 'auto-flow') >= 0) {
        const dense = listIndexOf(words, 'dense') >= 0;
        out[5] = i === 0 ? (dense ? 'dense' : 'row') : dense ? 'column dense' : 'column';
        out[3 + i] = listFilter(words, (word) => word !== 'auto-flow' && word !== 'dense').join(' ') || 'auto';
      } else if (i === 0 && listSome(words, (word) => /^["']/.test(word))) {
        const areas = [];
        const tracks = [];
        for (const word of each(words)) {
          const last = listLast(tracks);
          if (/^["']/.test(word)) {
            listPush(areas, word);
            listPush(tracks, 'auto');
          } else if (word[0] !== '[') tracks[tracks.length - 1] = word;
          else if (!/\w/.test(word)) continue;
          else if (last?.[0] === '[') tracks[tracks.length - 1] = `${last.slice(0, -1)} ${word.slice(1)}`;
          else listPush(tracks, word);
        }
        out[0] = tracks.join(' ');
        out[2] = areas.join(' ');
      } else out[i] = listFilter(words, (word) => !/^\[\s*\]$/.test(word)).join(' ');
    }
    return out;
  }

  // The value of a shorthand made of its longhands in `map`, and their priority.
  // `null` if there is none.
  function joinShorthand(map, name, names, check) {
    const first = map.get(names[0]);
    if (first === undefined) return null;
    const { 0: value, 1: priority, 2: from } = first;
    const values = [];
    let same = from !== undefined && from.name === name;
    for (let i = 0; i < names.length; i++) {
      const one = map.get(names[i]);
      if (one === undefined || one[1] !== priority) return null;
      if (one[2] !== from) same = false;
      listPush(values, one[0]);
    }
    if (same && from.whole) return [from.value, priority];
    if (same && from.text !== undefined) return from.text === null ? null : [from.text, priority];
    let text = null;
    if (listEvery(values, (one) => one === value) && isWide(value)) text = value;
    else if (name !== 'all' && !listSome(values, (one) => one === '' || isWide(one) || /(?:var|env|attr|if)\(/i.test(one))) {
      text = joinValue(name, names, values);
      // What the engine would not read back as the same stays in longhands.
      if (text !== null && check(name, text) === undefined) text = null;
      const again = text && splitShorthand(name, text, check);
      if (!again || !listEvery(again.values, (one, i) => one === values[i])) text = null;
    }
    if (same) from.text = text;
    return text === null ? null : [text, priority];
  }

  function joinValue(name, names, values) {
    const { kind, initial } = shorthands().get(name);
    if (kind !== 'layers' && kind !== 'range' && kind !== 'position') return joinRow(name, kind, values, initial);
    const columns = listMap(values, (value) => splitCss(value, ','));
    const n = columns[0].length;
    if (n === 0 || n > 256) return null;
    if (listSome(columns, (column, i) => column.length !== (kind === 'layers' && isSingle(names[i]) ? 1 : n))) return null;
    const rows = [];
    for (let i = 0; i < n; i++) {
      const row = listMap(columns, (column, k) => (column.length === n ? column[i] : names[k] === 'background-color' && i + 1 < n ? 'transparent' : column[0]).trim());
      // Only the last layer has a colour.
      if (name === 'background' && n > 1) row[8] = i + 1 < n ? 'transparent' : columns[8][0];
      listPush(rows, joinRow(name, kind, row, initial));
    }
    return listSome(rows, (row) => row === null) ? null : rows.join(', ');
  }

  function joinSides(v) {
    if (v.length === 2) return v[0] === v[1] ? v[0] : v.join(' ');
    return listSlice(v, 0, v[1] !== v[3] ? 4 : v[0] !== v[2] ? 3 : v[0] !== v[1] ? 2 : 1).join(' ');
  }

  // The text is read again after this, so it does not matter what comes out if
  // the values do not fit together.
  function joinRow(name, kind, v, initial) {
    // Without what says nothing.
    const some = (from, to = v.length) => {
      const all = [];
      for (let i = from; i < to; i++) if (v[i] !== initial[i]) listPush(all, v[i]);
      return all;
    };
    const text = (...parts) => listFilter(listFlat(parts), (part) => part !== '').join(' ');
    switch (kind) {
      case 'sides': case 'sizes': return joinSides(v);
      case 'place': return name === 'place-content' && /baseline$/.test(v[0]) ? v.join(' ') : joinSides(v);
      case 'radius': {
        const axis = (i) => joinSides(listMap(v, (one) => {
          const both = cssWords(one);
          return both[i] ?? both[0];
        }));
        const x = axis(0);
        const y = axis(1);
        return x === y ? x : `${x} / ${y}`;
      }
      case 'flex': return v.join(' ');
      case 'container': return v[1] === 'normal' ? v[0] : `${v[0]} / ${v[1]}`;
      case 'lines': {
        const implied = (line) => (/^(?:span|auto)$|[\s(]|^[+-]?\.?\d/i.test(line) ? 'auto' : line);
        let n = v.length;
        while (n > 1 && v[n - 1] === implied(v[n === 4 ? 1 : 0])) n--;
        return listSlice(v, 0, n).join(' / ');
      }
      case 'grid': return joinGrid(v);
      case 'clamp': {
        if (v[2] === 'normal') return 'none';
        if (name !== 'line-clamp') return v[0];
        return text(v[0], v[1] === 'ellipsis' ? '' : v[1], v[2] === 'collapse' ? '' : v[2]);
      }
      case 'synthesis': return listFilter(['weight', 'style', 'small-caps'], (_, i) => v[i] === 'auto').join(' ') || 'none';
      case 'space': {
        switch (v.join(' ')) {
          case 'collapse wrap': return 'normal';
          case 'collapse nowrap': return 'nowrap';
          case 'preserve nowrap': return 'pre';
          case 'preserve wrap': return 'pre-wrap';
          case 'preserve-breaks wrap': return 'pre-line';
        }
        return text(some(0));
      }
      case 'range': {
        // Left out, the end is in the same named range.
        const m = /^[a-z-]+/.exec(v[0]);
        return v[1] === (m === null ? 'normal' : m[0]) ? v[0] : v.join(' ');
      }
      case 'position': return v.join(' ');
      case 'words': return some(0).join(' ') || 'normal';
      case 'font':
        // The others are newer than the shorthand.
        if (v[1] !== 'normal' && v[1] !== 'small-caps') return '';
        return text(some(0, 4), v[5] === 'normal' ? v[4] : `${v[4]} / ${v[5]}`, v[6]);
      case 'offset': {
        const start = v[1] === 'none' ? v[0] : text(some(0, 4));
        return v[4] === 'auto' ? start : `${start} / ${v[4]}`;
      }
      case 'image': {
        const outset = v[3] === initial[3] ? '' : ` / ${v[3]}`;
        const slice = outset || v[2] !== initial[2] ? `${v[1]} / ${v[2]}${outset}` : some(1, 2);
        return text(some(0, 1), slice, some(4)) || 'none';
      }
      case 'line': return some(0, 3).join(' ') || 'none';
      case 'layers': {
        if (name === 'transition' || name === 'animation') {
          const at = name === 'transition' ? 1 : 0;
          const out = some(0, name === 'transition' ? 5 : 8);
          // The first time is the duration.
          if (v[at] === '0s' && v[at + 2] !== '0s') listSplice(out, at === 1 && v[0] !== 'all' ? 1 : 0, 0, '0s');
          return out.join(' ') || initial[name === 'transition' ? 0 : 7];
        }
        const isMask = name === 'mask';
        const size = isMask ? 2 : 3;
        const box = isMask ? 4 : 6;
        const place = v[size] !== initial[size] ? [...each(listSlice(v, 1, size)), '/', v[size]] : some(1, size).length > 0 ? listSlice(v, 1, size) : [];
        const boxes = v[box] === v[box + 1] && !(isMask && v[box] === 'border-box') ? v[box] : some(box, box + 2).length > 0 ? listSlice(v, box, box + 2) : [];
        return text(some(0, 1), place, some(size + 1, box), boxes, some(box + 2)) || 'none';
      }
    }
    if (name === 'text-box' && v[0] === 'none' && v[1] === 'auto') return 'normal';
    return some(0).join(' ') || v[0];
  }

  function joinGrid(v) {
    const flow = v[5] ?? 'row';
    const dense = flow.includes('dense') ? ' dense' : '';
    const auto = (tracks) => `auto-flow${dense}${tracks === 'auto' ? '' : ` ${tracks}`}`;
    if (v.length > 3 && (flow !== 'row' || v[3] !== 'auto' || v[4] !== 'auto')) {
      if (v[2] !== 'none') return null;
      if (flow.includes('column')) return v[1] === 'none' && v[3] === 'auto' ? `${v[0]} / ${auto(v[4])}` : null;
      return v[0] === 'none' && v[4] === 'auto' ? `${auto(v[3])} / ${v[1]}` : null;
    }
    if (v[2] === 'none') return v[0] === 'none' && v[1] === 'none' ? 'none' : `${v[0]} / ${v[1]}`;
    // Each row of areas with its track.
    const areas = cssWords(v[2]);
    const out = [];
    let at = 0;
    for (const word of each(cssWords(v[0]))) {
      if (word[0] === '[') {
        listPush(out, word);
        continue;
      }
      if (at >= areas.length) return null;
      listPush(out, areas[at++]);
      if (word !== 'auto') listPush(out, word);
    }
    if (at !== areas.length) return null;
    return out.join(' ') + (v[1] === 'none' ? '' : ` / ${v[1]}`);
  }

  // The kind of a property that is about sides or sizes, and whether it goes by
  // the text (`margin-inline-start`) and not by the box: `null` for all others.
  // Of two that may be about the same side the later one counts.
  function sideKind(name) {
    const m = /^(margin|padding|border|inset|scroll-margin|scroll-padding|contain-intrinsic|overflow|overscroll-behavior|(?:min-|max-)?(?=(?:inline|block)-size$|width$|height$))|^(?:top|right|bottom|left)$/.exec(name);
    if (m === null || /^border-(?:image|spacing|collapse)/.test(name)) return null;
    const isLogical = /(?:^|-)(?:inline|block|start|end)(?:-|$)/.test(name);
    return { family: m[1] ?? 'inset', isLogical };
  }

  // Whether the block has one that is about the same sides in the other way.
  function hasOtherKind(map, name) {
    const own = sideKind(name);
    if (own === null) return false;
    for (const other of each(map.keys())) {
      const kind = sideKind(other);
      if (kind !== null && kind.family === own.family && kind.isLogical !== own.isLogical) return true;
    }
    return false;
  }

  // Puts a declaration of any property in a block. Of a longhand that is there
  // only the value changes, everything else goes behind the others. One in the
  // text of a block (`written`) does not replace what is important. `false` if
  // nothing changes.
  function putDeclaration(map, name, value, priority, check, written) {
    const names = longhandsOf(name);
    const parts = names && splitShorthand(name, value, check);
    const isLast = written || hasOtherKind(map, names ? names[0] : name);
    if (parts) {
      const { values, from } = parts;
      const is = (long, i) => {
        const old = map.get(long);
        return old !== undefined && old[0] === values[i] && old[1] === priority && (old[2] === from || !old[2]?.whole && !from.whole);
      };
      if (!isLast && !map.has(name) && listEvery(names, is)) {
        for (const long of each(names)) map.get(long)[2] = from;
        return false;
      }
      map.delete(name);
      for (let i = 0; i < names.length; i++) {
        if (written && priority === '' && map.get(names[i])?.[1]) continue;
        map.delete(names[i]);
        map.set(names[i], [values[i], priority, from]);
      }
      return true;
    }
    const old = map.get(name);
    if (written && priority === '' && old?.[1]) return false;
    if (old !== undefined && old[0] === value && old[1] === priority) {
      // `all` says it as well.
      if (old[2]?.name === 'all') return false;
      if (!isLast && !old[2]?.whole) return false;
    }
    // A shorthand that stays whole overrides its longhands.
    if (names) for (const long of each(names)) if (!written || priority !== '' || !map.get(long)?.[1]) map.delete(long);
    // What overrides a shorthand that is written whole comes after that.
    if (isLast || names || old?.[2]?.whole) map.delete(name);
    map.set(name, [value, priority, undefined]);
    return true;
  }

  // Removes a property with its longhands; whether there was one.
  function dropDeclaration(map, name) {
    let found = map.delete(name);
    const names = longhandsOf(name);
    if (names) for (const long of each(names)) found = map.delete(long) || found;
    return found;
  }

  // `cssText`: longhands that make up a shorthand are written as one.
  function formatStyle(map, check) {
    const { over } = (shorthands(), shorthands);
    const done = new Set();
    const out = new Map();
    // Whether a declaration of the other kind is among those of a shorthand.
    let order;
    const isMixed = (names) => {
      const own = sideKind(names[0]);
      if (own === null || !hasOtherKind(map, names[0])) return false;
      order ??= [...each(map.keys())];
      let first = -1;
      let last = -1;
      listEach(order, (name, i) => {
        if (listIndexOf(names, name) < 0) return;
        if (first < 0) first = i;
        last = i;
      });
      return listSome(listSlice(order, first, last), (name) => {
        const kind = sideKind(name);
        return kind !== null && kind.family === own.family && kind.isLogical !== own.isLogical;
      });
    };
    const hasAll = map.size > 100 && listEvery(longhandsOf('all'), (long) => map.has(long));
    for (const { 0: name, 1: one } of each(map)) {
      if (done.has(name)) continue;
      const { 2: from } = one;
      if (from?.whole && (from.name !== 'all' || hasAll)) {
        out.set(from.name, [from.value, one[1]]);
        continue;
      }
      for (const wider of each(over.get(name) ?? [])) {
        const names = longhandsOf(wider);
        if (listSome(names, (long) => done.has(long) || !map.has(long)) || isMixed(names)) continue;
        const joined = joinShorthand(map, wider, names, check);
        if (joined === null) continue;
        for (const long of each(names)) done.add(long);
        out.set(wider, joined);
        break;
      }
      if (!done.has(name)) out.set(name, one);
    }
    return formatDeclarations(out);
  }
