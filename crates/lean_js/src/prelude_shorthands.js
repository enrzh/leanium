  // CSSOM shorthand expansion and serialization.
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
    if (name === 'all') return groups.all ??= listFilter(cssNames(), (k) => k[0] !== '-' && k !== 'direction' && k !== 'unicode-bidi' && !shorthand.test(k));
    return groups().get(name)?.names ?? null;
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
    if (/(?:var|env|attr)\(/i.test(value)) {
      const blank = listMap(names, () => '');
      blank.pending = { name, value };
      return blank;
    }
    if (/^(inherit|initial|unset|revert|revert-layer)$/.test(value)) return listMap(names, () => value);
    if (groups().has(name)) return splitGroup(name, value, names, check);
    if (name === 'all') return null;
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
    const pending = map.get(names[0])?.[2];
    if (pending || listSome(values, (v) => !v)) {
      return pending?.name === name && listEvery(names, (k) => map.get(k)[2] === pending) ? [pending.value, priority] : null;
    }
    const whole = listEvery(values, (v) => v === values[0]);
    let text;
    if (listSome(values, (v) => /(?:var|env|attr)\(/i.test(v) || /^(?:inherit|initial|unset|revert|revert-layer)$/.test(v))) {
      if (!whole) return null;
      text = values[0];
    } else if (name === 'all') return null;
    else if (groups().has(name)) {
      text = joinGroup(name, names, values, check);
      if (!text) return null;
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

  function putDeclaration(map, name, value, priority, check) {
    const names = longhandsOf(name);
    const parts = names && splitShorthand(name, value, names, check);
    const put = (key, v) => {
      if (!priority && map.get(key)?.[1]) return;
      map.delete(key);
      map.set(key, [v, priority, parts?.pending]);
    };
    if (!parts) return put(name, value);
    for (let i = 0; i < names.length; i++) put(names[i], parts[i]);
  }

  function formatStyle(map, check) {
    const done = new Set(), out = new Map();
    groups();
    let all = groups.all && map.size >= groups.all.length;
    for (const { 0: name, 1: one } of each(map)) {
      if (done.has(name)) continue;
      const candidates = listSlice(groups.reverse.get(name) ?? []);
      const simple = shorthandOver(name);
      if (simple) listPush(candidates, simple);
      if (all && listIndexOf(groups.all, name) >= 0) {
        listUnshift(candidates, 'all');
        all = false;
      }
      for (const over of each(candidates)) {
        const names = longhandsOf(over);
        if (listSome(names, (k) => done.has(k))) continue;
        const joined = joinShorthand(map, over, names, check);
        if (!joined) continue;
        for (const long of each(names)) done.add(long);
        out.set(over, joined);
        break;
      }
      if (!done.has(name) && one[0] !== undefined && !one[2]) out.set(name, one);
    }
    return formatDeclarations(out);
  }

  // CSSOM names (logical sides remain logical even if layout maps them to physical sides).
  function groups() {
    if (groups.table) return groups.table;
    const table = new Map(), reverse = new Map();
    const add = (name, keys, initial = '') => {
      const names = keys.split(' ');
      table.set(name, { names, defaults: initial.split('|') });
      for (const key of each(names)) {
        if (!reverse.has(key)) reverse.set(key, []);
        listPush(reverse.get(key), name);
      }
    };
    const triple = (prefix) => listMap(['width', 'style', 'color'], (k) => prefix + '-' + k).join(' ');
    const edge = 'medium|none|currentcolor';
    const image = 'border-image-source border-image-slice border-image-width border-image-outset border-image-repeat';
    const reset = 'none|100%|1|0|stretch';
    for (const axis of each(['', 'inline', 'block'])) {
      const sides = axis ? [axis + '-start', axis + '-end'] : ['top', 'right', 'bottom', 'left'];
      const prefix = axis ? 'border-' + axis : 'border';
      add(prefix, listMap(sides, (side) => triple('border-' + side)).join(' ') + (axis ? '' : ' ' + image),
        listMap(sides, () => edge).join('|') + (axis ? '' : '|' + reset));
      for (const side of each(sides)) add('border-' + side, triple('border-' + side), edge);
      if (axis) for (const kind of each(['width','style','color'])) add(prefix + '-' + kind, prefix + '-start-' + kind + ' ' + prefix + '-end-' + kind);
    }
    add('outline', triple('outline'), 'medium|none|auto');
    add('column-rule', triple('column-rule'), edge);
    add('border-radius', 'border-top-left-radius border-top-right-radius border-bottom-right-radius border-bottom-left-radius');
    add('border-image', image, reset);
    add('mask-border', image.replace(/border-image/g, 'mask-border') + ' mask-border-mode', 'none|0|auto|0|stretch|alpha');
    add('flex', 'flex-grow flex-shrink flex-basis', '1|1|0%');
    add('flex-flow', 'flex-direction flex-wrap', 'row|nowrap');
    add('columns', 'column-width column-count', 'auto|auto');
    add('container', 'container-name container-type', 'none|normal');
    add('grid-area', 'grid-row-start grid-column-start grid-row-end grid-column-end');
    for (const axis of each(['row','column'])) add('grid-' + axis, 'grid-' + axis + '-start grid-' + axis + '-end');
    const template = 'grid-template-rows grid-template-columns grid-template-areas';
    add('grid', template + ' grid-auto-rows grid-auto-columns grid-auto-flow', 'none|none|none|auto|auto|row');
    add('grid-template', template, 'none|none|none');
    add('list-style', 'list-style-position list-style-image list-style-type', 'outside|none|disc');
    add('text-decoration', 'text-decoration-line text-decoration-style text-decoration-color text-decoration-thickness', 'none|solid|currentcolor|auto');
    add('text-emphasis', 'text-emphasis-style text-emphasis-color', 'none|currentcolor');
    add('-webkit-text-stroke', '-webkit-text-stroke-width -webkit-text-stroke-color', '0px|currentcolor');
    add('text-wrap', 'text-wrap-mode text-wrap-style', 'wrap|auto');
    add('white-space', 'white-space-collapse text-wrap-mode', 'collapse|wrap');
    add('text-box', 'text-box-trim text-box-edge', 'trim-both|auto');
    add('position-try', 'position-try-order position-try-fallbacks', 'normal|none');
    add('contain-intrinsic-size', 'contain-intrinsic-width contain-intrinsic-height');
    add('line-clamp', 'max-lines block-ellipsis continue', 'none|auto|discard');
    add('offset', 'offset-position offset-path offset-distance offset-rotate offset-anchor', 'normal|none|0px|auto|auto');
    const variants = 'font-variant-ligatures font-variant-numeric font-variant-east-asian font-variant-position font-variant-emoji';
    add('font', 'font-style font-variant-caps font-weight font-stretch font-size line-height font-family ' + variants +
      ' font-kerning font-feature-settings font-variation-settings font-size-adjust font-language-override font-optical-sizing',
      'normal|normal|normal|normal|medium|normal|serif|normal|normal|normal|normal|normal|auto|normal|normal|none|normal|auto');
    add('font-variant', 'font-variant-caps ' + variants, 'normal|normal|normal|normal|normal|normal');
    add('font-synthesis', 'font-synthesis-weight font-synthesis-style font-synthesis-small-caps', 'none|none|none');
    add('transition', 'transition-duration transition-timing-function transition-delay transition-behavior transition-property', '0s|ease|0s|normal|all');
    add('animation', 'animation-duration animation-timing-function animation-delay animation-iteration-count animation-direction animation-fill-mode animation-play-state animation-composition animation-name animation-range-start animation-range-end', '0s|ease|0s|1|normal|none|running|replace|none|normal|normal');
    add('animation-range', 'animation-range-start animation-range-end', 'normal|normal');
    add('background', 'background-image background-repeat background-attachment background-position background-size background-origin background-clip background-color', 'none|repeat|scroll|0% 0%|auto|padding-box|border-box|transparent');
    add('mask', 'mask-image mask-repeat mask-position mask-size mask-origin mask-clip mask-composite', 'none|repeat|0% 0%|auto|border-box|border-box|add');
    groups.reverse = reverse;
    return groups.table = table;
  }

  function cssWords(value) {
    return listFilter(splitCss(value.trim().replace(/[\t\n\r\f]/g, ' '), ' '), (v) => v !== '');
  }

  function splitGroup(name, value, names, check) {
    const defaults = groups().get(name).defaults;
    const layers = /^(background|mask|animation|transition|animation-range)$/.test(name);
    const rows = layers ? splitCss(value, ',') : [value];
    if (!rows.length || rows.length > 256) return null;
    const columns = listMap(names, () => []);
    for (const row of each(rows)) {
      const v = splitRow(name, row.trim(), names, defaults, check);
      if (!v || v.length !== names.length) return null;
      for (let i = 0; i < names.length; i++) listPush(columns[i], v[i]);
    }
    return listMap(columns, (c, i) => names[i] === 'background-color' ? c[c.length - 1] : c.join(', '));
  }

  function splitRow(name, value, names, defaults, check) {
    const out = listSlice(defaults);
    const slash = listMap(splitCss(value, '/'), (v) => v.trim());
    const words = cssWords(slash[0] ?? '');
    if (!words.length || words.length > 128) return null;
    if (name === 'border-radius') {
      const sides = (a) => [a[0], a[1] ?? a[0], a[2] ?? a[0], a[3] ?? a[1] ?? a[0]];
      const y = sides(slash[1] ? cssWords(slash[1]) : words);
      return listMap(sides(words), (x, i) => x === y[i] ? x : x + ' ' + y[i]);
    }
    if (name === 'container') return [slash[0], slash[1] ?? 'normal'];
    if (/^grid-(area|row|column)$/.test(name)) {
      return listMap(names, (_, i) => {
        const other = slash[i === 3 ? 1 : 0];
        return slash[i] ?? (other && !/^(?:span|auto)$|\s|^[+-]?\d/.test(other) ? other : 'auto');
      });
    }
    if (name === 'grid' || name === 'grid-template') {
      for (let i = 0; i < slash.length; i++) {
        const axis = slash[i];
        if (axis.includes('auto-flow')) {
          out[5] = (i ? 'column' : 'row') + (axis.includes('dense') ? ' dense' : '');
          out[3+i] = axis.replace(/\b(auto-flow|dense)\b/g, '').trim() || 'auto';
        } else if (/["']/.test(axis)) {
          const areas = [], tracks = [];
          for (const w of each(cssWords(axis))) {
            if (/^["']/.test(w)) { listPush(areas, w); listPush(tracks, 'auto'); }
            else if (tracks.length) tracks[tracks.length - 1] = w;
          }
          out[2] = areas.join(' ');
          out[0] = tracks.join(' ');
        } else out[i] = axis;
      }
      return out;
    }
    if (name === 'flex') {
      if (value === 'none') return ['0','0','auto'];
      let n = 0;
      for (const w of each(words)) out[/^[+]?([\d.]+)$/.test(w) && n < 2 ? n++ : 2] = w;
      return out;
    }
    if (name === 'contain-intrinsic-size') {
      const a = words[0] === 'auto' ? 2 : 1;
      const x = listSlice(words, 0, a).join(' ');
      return [x, listSlice(words, a).join(' ') || x];
    }
    if (name === 'white-space') {
      switch (value) {
        case 'normal': return out;
        case 'pre': return ['preserve','nowrap'];
        case 'pre-wrap': return ['preserve','wrap'];
        case 'pre-line': return ['preserve-breaks','wrap'];
      }
      for (const w of each(words)) out[/^(nowrap|wrap)$/.test(w) ? 1 : 0] = w;
      return out;
    }
    if (name === 'font-synthesis') return listMap(['weight','style','small-caps'], (k) => listIndexOf(words,k) >= 0 ? 'auto' : 'none');
    if (name === 'font-variant' && value === 'normal') return out;
    if (name === 'list-style' && value === 'none') return ['outside','none','none'];
    if (name === 'line-clamp' && value === 'none') return ['none','no','normal'];
    if (name === 'text-box' && value === 'normal') return ['none','auto'];
    if (name === 'animation-range') {
      const cut = words.length > 1 && /[%(]|\d/.test(words[1]) && /^[a-z-]+$/.test(words[0]) ? 2 : 1;
      return [listSlice(words,0,cut).join(' '), listSlice(words,cut).join(' ') || (/^[a-z-]+$/.test(words[0]) ? words[0] : 'normal')];
    }
    if (name === 'font') {
      const size = listFindIndex(words, (w) => /^(?:0|[\d.]+(?:%|[a-z]+)|(?:xx?-|xxx-)?(?:small|large)|medium|smaller|larger|math|(?:calc|min|max|clamp)\(.*\))$/i.test(w) && !/deg$/.test(w));
      if (size < 0) return null;
      out[4] = words[size];
      const family = slash[1] ? cssWords(slash[1]) : listSlice(words, size+1);
      if (slash[1]) out[5] = listShift(family);
      out[6] = family.join(' ');
      words.length = size;
    }
    if (name === 'position-try') {
      if (/^(normal|most-)/.test(words[0])) out[0] = listShift(words);
      out[1] = words.join(' ');
      return out;
    }
    if (name === 'offset' && slash[1]) out[4] = slash[1];
    if ((name === 'background' || name === 'mask') && slash[1]) {
      const tail = cssWords(slash[1]);
      const size = name === 'mask' ? 3 : 4;
      out[size] = listShift(tail);
      if (tail.length && check(names[size], out[size] + ' ' + tail[0]) !== undefined) out[size] += ' ' + listShift(tail);
      for (const w of each(tail)) listPush(words, w);
    }
    if ((name === 'border-image' || name === 'mask-border') && slash[1] !== undefined) {
      for (let i = 1; i < slash.length; i++) {
        const tail = cssWords(slash[i]);
        while (tail.length && /^(stretch|repeat|round|space|alpha|luminance)$/.test(tail[tail.length-1])) listPush(words, listPop(tail));
        if (tail.length) out[i+1] = tail.join(' ');
      }
    }
    // Ask the same longhand parsers that validated the shorthand. Match the
    // longest prefix, keeping time values in duration/delay order.
    const taken = new Set();
    const count = /^border(?:-block|-inline)?$/.test(name) ? 3 : name === 'font' ? 4 : name === 'animation' ? 9 : names.length;
    for (let i = 0; i < words.length;) {
      if (name === 'font' && words[i] === 'normal') { i++; continue; }
      let found = false;
      for (let j = 0; j < count; j++) {
        if (taken.has(j) || /^(background|mask)-size$/.test(names[j])) continue;
        const multi = /(?:position|repeat|slice|decoration-line|emphasis-style|variant-|box-edge|offset-rotate|font-style)/.test(names[j]);
        for (let end = Math.min(words.length, i + (multi ? 8 : 1)); end > i; end--) {
          const v = check(names[j], listSlice(words,i,end).join(' '));
          if (v === undefined) continue;
          out[j] = v;
          taken.add(j);
          i = end;
          found = true;
          break;
        }
        if (found) break;
      }
      if (!found) return null;
    }
    if (count === 3 && names.length > 3 && name.startsWith('border')) {
      for (let j = 3; j < (name === 'border' ? 12 : 6); j++) out[j] = out[j%3];
    }
    const origin = listIndexOf(names, name + '-origin');
    if (taken.has(origin) && !taken.has(origin+1)) out[origin+1] = out[origin];
    return out;
  }

  function joinGroup(name, names, values, check) {
    const defaults = groups().get(name).defaults;
    const layered = /^(background|mask|animation|transition|animation-range)$/.test(name);
    const columns = listMap(values, (v, i) => layered && names[i] !== 'background-color' ? listMap(splitCss(v, ','), (x) => x.trim()) : [v]);
    const n = columns[0].length;
    if (n > 256 || listSome(columns, (c,i) => names[i] !== 'background-color' && c.length !== n)) return null;
    const rows = [];
    for (let i = 0; i < n; i++) {
      const row = listMap(columns, (c,j) => names[j] === 'background-color' && i+1 < n ? 'transparent' : c[i] ?? c[0]);
      const text = joinRow(name, names, row, defaults);
      if (!text) return null;
      listPush(rows, text);
    }
    const result = rows.join(', ');
    const parts = splitGroup(name, result, names, check);
    return parts && listEvery(parts, (v,i) => v === values[i]) ? result : null;
  }

  function joinRow(name, names, v, d) {
    const omit = (a,b) => listFilter(listSlice(v,a,b), (x,i) => x !== d[a+i]).join(' ');
    if (name === 'border-radius') {
      const axis = (i) => {
        const a = listMap(v, (x) => { const pair = cssWords(x); return pair[i] ?? pair[0]; });
        return listSlice(a,0,a[1] !== a[3] ? 4 : a[0] !== a[2] ? 3 : a[0] !== a[1] ? 2 : 1).join(' ');
      };
      const x = axis(0), y = axis(1);
      return x === y ? x : x + ' / ' + y;
    }
    if (/^border(?:-block|-inline)?$/.test(name)) return omit(0,3) || 'medium';
    if (/^border-(block|inline)-(color|style|width)$/.test(name) || name === 'contain-intrinsic-size') return v[0] === v[1] ? v[0] : v.join(' ');
    if (name === 'container') return v[0] + (v[1] === 'normal' ? '' : ' / ' + v[1]);
    if (name === 'flex') return v.join(' ') === '0 0 auto' ? 'none' : v.join(' ');
    if (/^grid-(row|column|area)$/.test(name)) {
      let count = v.length;
      while (count > 1) {
        const ref = v[count === 4 ? 1 : 0];
        if (v[count-1] !== (/^(?:span|auto)$|\s|^[+-]?\d/.test(ref) ? 'auto' : ref)) break;
        count--;
      }
      return listSlice(v,0,count).join(' / ');
    }
    if (name === 'grid' || name === 'grid-template') {
      let rows = v[0], cols = v[1];
      if (v[2] !== 'none') {
        const tracks = cssWords(rows);
        rows = listMap(cssWords(v[2]), (area,i) => area + (tracks[i] === 'auto' ? '' : ' ' + tracks[i])).join(' ');
      } else if (v[5]?.includes('column')) cols = 'auto-flow' + (v[5].includes('dense') ? ' dense' : '') + ' ' + v[4];
      else if (v[3] && (v[3] !== 'auto' || v[5] !== 'row')) rows = 'auto-flow' + (v[5].includes('dense') ? ' dense' : '') + ' ' + v[3];
      return rows === 'none' && cols === 'none' ? 'none' : rows + ' / ' + cols;
    }
    if (name === 'font') return (omit(0,4) + ' ' + v[4] + (v[5] === 'normal' ? '' : ' / ' + v[5]) + ' ' + v[6]).trim();
    if (name === 'font-synthesis') return listFilter(['weight','style','small-caps'], (_,i) => v[i] === 'auto').join(' ') || 'none';
    if (name === 'font-variant') return omit(0,v.length) || 'normal';
    if (name === 'white-space') {
      switch (v.join(' ')) {
        case 'collapse wrap': return 'normal';
        case 'collapse nowrap': return 'nowrap';
        case 'preserve nowrap': return 'pre';
        case 'preserve wrap': return 'pre-wrap';
        case 'preserve-breaks wrap': return 'pre-line';
      }
    }
    if (name === 'line-clamp') return v[0] === 'none' ? 'none' : (v[0] + ' ' + omit(1,2)).trim();
    if (name === 'text-box' && v[0] === 'none') return 'normal';
    if (name === 'list-style' && v[2] === 'none' && v[1] === 'none') return (omit(0,1) + ' none').trim();
    if (name === 'animation' || name === 'transition') {
      const end = name === 'animation' ? 9 : 5;
      return ((v[2] !== '0s' && v[0] === '0s' ? '0s ' : '') + omit(0,end)) || v[end-1];
    }
    if (name === 'animation-range') return v[0] + (v[1] === v[0].split(' ')[0] ? '' : ' ' + v[1]);
    if (name === 'background' || name === 'mask') {
      const p = name === 'mask' ? 2 : 3;
      const pos = v[p+1] !== 'auto' ? v[p] + ' / ' + v[p+1] : omit(p,p+1);
      const box = v[p+2] === v[p+3] ? v[p+2] : omit(p+2,p+4) ? v[p+2] + ' ' + v[p+3] : '';
      return listFilter([omit(0,p),pos,box,omit(p+4,v.length)], Boolean).join(' ') || 'none';
    }
    if (name === 'border-image' || name === 'mask-border') {
      const slice = omit(2,4) ? v[1] + ' / ' + v[2] + (omit(3,4) ? ' / ' + v[3] : '') : omit(1,2);
      return listFilter([omit(0,1),slice,omit(4,v.length)], Boolean).join(' ') || 'none';
    }
    if (name === 'offset') return (omit(0,4) || 'none') + (v[4] === 'auto' ? '' : ' / ' + v[4]);
    return omit(0,v.length) || v[0];
  }
