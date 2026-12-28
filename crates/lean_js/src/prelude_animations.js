  // ===== prelude_animations.js: Web Animations =====

  // The times of an animation of script are kept here, by the rules of Web
  // Animations: the host is told when it starts or is stopped and has the styles
  // move. Those of style sheets belong to the host, and are asked for whenever
  // script wants to know something about them. Nothing of this exists before a
  // page asks for it.
  const animationParts = () => {
    const host = native.part(4);
    const moves = host.animates();
    const fail = (name, message) => { throw new DOMException(message, name); };
    const wrong = (message) => { throw new TypeError(message); };
    const plain = Object.prototype;
    const inform = (object, members) => assign(create(plain), object, members);

    // ----- easing -----

    const NUMBER = '[+-]?(?:\\d+\\.?\\d*|\\.\\d+)(?:e[+-]?\\d+)?';
    const isNumber = new RegExp(`^${NUMBER}$`, 'i');
    const curves = {
      __proto__: null, ease: [0.25, 0.1, 0.25, 1], 'ease-in': [0.42, 0, 1, 1], 'ease-out': [0, 0, 0.58, 1], 'ease-in-out': [0.42, 0, 0.58, 1],
    };
    const curve = ({ 0: x1, 1: y1, 2: x2, 3: y2 }) => {
      const on = (a, b, t) => (((1 - 3 * b + 3 * a) * t + (3 * b - 6 * a)) * t + 3 * a) * t;
      const outside = (x) => {
        if (x < 0) return x1 > 0 ? x * y1 / x1 : y1 === 0 && x2 > 0 ? x * y2 / x2 : 0;
        return 1 + (x2 < 1 ? (x - 1) * (y2 - 1) / (x2 - 1) : y2 === 1 && x1 < 1 ? (x - 1) * (y1 - 1) / (x1 - 1) : 0);
      };
      return (x) => {
        if (x === 0 || x === 1) return x;
        if (x < 0 || x > 1) return outside(x);
        let from = 0;
        let to = 1;
        for (let i = 0; i < 50; i++) {
          const middle = (from + to) / 2;
          if (on(x1, x2, middle) < x) from = middle;
          else to = middle;
        }
        return on(y1, y2, (from + to) / 2);
      };
    };
    const jumps = (count, at) => (x, before) => {
      let step = Math.floor(x * count);
      if (at === 'start' || at === 'jump-both') step++;
      if (before && x * count % 1 === 0) step--;
      const steps = at === 'jump-both' ? count + 1 : at === 'jump-none' ? count - 1 : count;
      if (x >= 0 && step < 0) step = 0;
      if (x <= 1 && step > steps) step = steps;
      return step / steps;
    };
    const lines = (points) => (x) => {
      let i = 1;
      while (i < points.length - 1 && points[i][0] <= x) i++;
      const { 0: { 0: x1, 1: y1 }, 1: { 0: x2, 1: y2 } } = [points[i - 1], points[i]];
      return x1 === x2 ? (x < x1 ? y1 : y2) : y1 + (x - x1) / (x2 - x1) * (y2 - y1);
    };
    // The points of `linear()`, with places for those that have none.
    const linearPoints = (body) => {
      const points = [];
      for (const part of each(body.split(','))) {
        const words = part.trim().split(/\s+/);
        const outputs = listFilter(words, (w) => isNumber.test(w));
        const places = listMap(listFilter(words, (w) => w.endsWith('%') && isNumber.test(w.slice(0, -1))), (w) => parseFloat(w) / 100);
        if (outputs.length !== 1 || places.length > 2 || outputs.length + places.length !== words.length) return null;
        listPush(points, [places[0] ?? null, +outputs[0]]);
        if (places.length === 2) listPush(points, [places[1], +outputs[0]]);
      }
      if (points.length < 2) return null;
      points[0][0] ??= 0;
      listLast(points)[0] ??= 1;
      let most = -Infinity;
      for (const p of each(points)) if (p[0] !== null) most = p[0] = Math.max(most, p[0]);
      for (let i = 1, last = 0; i < points.length; i++) {
        if (points[i][0] === null) continue;
        for (let k = last + 1; k < i; k++) points[k][0] = points[last][0] + (points[i][0] - points[last][0]) * (k - last) / (i - last);
        last = i;
      }
      return points;
    };
    const straight = { text: 'linear', at: (x) => x };
    // The text of an easing as it is shown and what it does, or an exception.
    const easings = new Map(each([['linear', straight]]));
    const readEasing = (given) => {
      const text = stripComments(`${given}`).replace(/\\([0-9a-f]{1,6})\s?/gi, (_, code) => String.fromCodePoint(Math.min(parseInt(code, 16), 0x10ffff)))
        .trim().toLowerCase();
      if (text in curves) return { text, at: curve(curves[text]) };
      if (text === 'step-start') return easingOf('steps(1, start)');
      if (text === 'step-end') return easingOf('steps(1)');
      const { 1: name, 2: body } = /^(cubic-bezier|steps|linear)\(([^()]*)\)?$/.exec(text) ?? wrong(`'${given}' is not a timing function`);
      const args = listMap(body.split(','), (a) => a.trim());
      if (name === 'cubic-bezier') {
        const n = listMap(args, Number);
        if (n.length === 4 && listEvery(args, (a) => isNumber.test(a)) && n[0] >= 0 && n[0] <= 1 && n[2] >= 0 && n[2] <= 1) {
          return { text: `cubic-bezier(${n.join(', ')})`, at: curve(n) };
        }
      } else if (name === 'steps') {
        const count = /^\+?\d+$/.test(args[0]) ? Math.min(+args[0], 1e9) : 0;
        const at = { 'jump-start': 'start', 'jump-end': 'end' }[args[1]] ?? args[1] ?? 'end';
        if (args.length <= 2 && /^(?:start|end|jump-none|jump-both)$/.test(at) && count >= (at === 'jump-none' ? 2 : 1)) {
          return { text: `steps(${count}${at === 'end' ? '' : `, ${at}`})`, at: jumps(count, at) };
        }
      } else {
        const points = linearPoints(body);
        if (points !== null) return { text: `linear(${listMap(points, ({ 0: x, 1: y }) => `${y} ${+(x * 100).toFixed(4)}%`).join(', ')})`, at: lines(points) };
      }
      return wrong(`'${given}' is not a timing function`);
    };
    const easingOf = (given) => {
      const key = `${given}`;
      let easing = easings.get(key);
      if (easing === undefined) {
        easing = readEasing(key);
        if (easings.size < 100) easings.set(copied(key), easing);
      }
      return easing;
    };

    // ----- timing -----

    const oneOf = (list, value, what) => {
      value = `${value}`;
      return list.includes(value) ? value : wrong(`'${value}' is not a ${what}`);
    };
    const finite = (value) => {
      value = Number(value);
      return Number.isFinite(value) ? value : wrong('the number is not finite');
    };
    const positive = (value) => {
      value = Number(value);
      return value >= 0 ? value : wrong('the number must not be negative');
    };
    const FILLS = ['none', 'forwards', 'backwards', 'both', 'auto'];
    const DIRECTIONS = ['normal', 'reverse', 'alternate', 'alternate-reverse'];
    const COMPOSITES = ['replace', 'add', 'accumulate'];
    const timingFields = {
      __proto__: null,
      delay: finite,
      direction: (v) => oneOf(DIRECTIONS, v, 'direction'),
      duration: (v) => (typeof v === 'string' ? (v === 'auto' ? v : wrong(`'${v}' is not a duration`)) : positive(v)),
      easing: (v) => easingOf(v).text,
      endDelay: finite,
      fill: (v) => oneOf(FILLS, v, 'fill mode'),
      iterationStart: (v) => finite(positive(v)),
      iterations: positive,
    };
    const initialTiming = () => ({
      delay: 0, direction: 'normal', duration: 'auto', easing: 'linear', endDelay: 0, fill: 'auto', iterationStart: 0, iterations: 1,
    });
    // Changes nothing if something is wrong.
    const readTiming = (timing, options) => {
      const changed = {};
      for (const name in timingFields) {
        const value = options[name];
        if (value !== undefined) changed[name] = timingFields[name](value);
      }
      return assign({}, timing, changed);
    };
    const lengthOf = (timing) => (timing.duration === 'auto' ? 0 : timing.duration);
    const activeOf = (timing) => (lengthOf(timing) === 0 || timing.iterations === 0 ? 0 : lengthOf(timing) * timing.iterations);
    const endOf = (timing) => Math.max(0, timing.delay + activeOf(timing) + timing.endDelay);
    // Where an effect is at a time of its animation.
    const momentOf = (timing, time, rate) => {
      const none = { phase: 'idle', progress: null, iteration: null };
      if (time === null) return none;
      const active = activeOf(timing);
      const end = endOf(timing);
      const from = Math.max(Math.min(timing.delay, end), 0);
      const to = Math.max(Math.min(timing.delay + active, end), 0);
      const phase = time < from || (rate < 0 && time === from) ? 'before'
        : time > to || (rate >= 0 && time === to) ? 'after' : 'active';
      const fills = (which) => timing.fill === which || timing.fill === 'both';
      if ((phase === 'before' && !fills('backwards')) || (phase === 'after' && !fills('forwards'))) return { ...none, phase };
      const own = phase === 'before' ? Math.max(time - timing.delay, 0)
        : phase === 'after' ? Math.max(Math.min(time - timing.delay, active), 0) : time - timing.delay;
      const { iterations, iterationStart, direction } = timing;
      const overall = (lengthOf(timing) === 0 ? (phase === 'before' ? 0 : iterations) : own / lengthOf(timing)) + iterationStart;
      let simple = overall === Infinity ? iterationStart % 1 : overall % 1;
      if (simple === 0 && phase !== 'before' && own === active && iterations !== 0) simple = 1;
      const iteration = phase === 'after' && iterations === Infinity ? Infinity : simple === 1 ? Math.floor(overall) - 1 : Math.floor(overall);
      const odd = iteration !== Infinity && iteration % 2 === 1;
      const forward = direction === 'normal' || (direction !== 'reverse' && odd === (direction === 'alternate-reverse'));
      const directed = forward ? simple : 1 - simple;
      const before = forward ? phase === 'before' : phase === 'after';
      return { phase, iteration, progress: easingOf(timing.easing).at(directed, before) };
    };

    // ----- keyframes -----

    // What cannot be animated.
    const fixed = /^(?:(?:animation|transition)(?:-.*)?|contain|direction|text-combine-upright|text-orientation|unicode-bidi|will-change|writing-mode)$/;
    // The name in CSS of a property of a keyframe, or null.
    const cssNameOf = (key) => {
      if (key.startsWith('--')) return key.length > 2 ? key : null;
      if (key.includes('-') || key === 'float' || key === 'offset') return null;
      const name = key === 'cssFloat' ? 'float' : key === 'cssOffset' ? 'offset'
        : key.replace(/[A-Z]/g, (c) => `-${c.toLowerCase()}`).replace(/^webkit-/, '-webkit-');
      return cssNameSet().has(name) && !fixed.test(name) ? name : null;
    };
    const scriptNameOf = (name) => (name.startsWith('--') ? name : name === 'float' ? 'cssFloat' : name === 'offset' ? 'cssOffset'
      : name.replace(/-([a-z])/g, (_, c) => c.toUpperCase()));
    const listOf = (value, convert) => {
      if (typeof value === 'object' && value !== null && value[Symbol.iterator] != null) return Array.from(value, convert);
      return [convert(value)];
    };
    const offsetOf = (value) => (value === null || value === undefined ? null : finite(value));
    const compositeOf = (value) => oneOf([...each(COMPOSITES), 'auto'], value, 'composite operation');
    const animated = (object) => listSort(listFilter(Object.keys(object), (key) => cssNameOf(key) !== null), (a, b) => (a < b ? -1 : 1));
    const spread = (frames) => {
      const all = frames.length;
      for (const f of each(frames)) f.at = f.offset;
      if (all === 0) return;
      frames[all - 1].at ??= 1;
      if (all > 1) frames[0].at ??= 0;
      for (let i = 1, last = 0; i < all; i++) {
        if (frames[i].at === null) continue;
        for (let k = last + 1; k < i; k++) frames[k].at = frames[last].at + (frames[i].at - frames[last].at) * (k - last) / (i - last);
        last = i;
      }
    };
    // The keyframes in either of the two notations: the offset that was given
    // and that which counts, easing, composite operation and declarations.
    const readFrames = (given) => {
      if (given === null || given === undefined) return [];
      if (typeof given !== 'object' && typeof given !== 'function') wrong('keyframes have to be an object');
      const frames = [];
      const iterate = given[Symbol.iterator];
      let places = true;
      const read = (frame, key, value) => {
        const text = native.cssValue(cssNameOf(key), value);
        if (text !== undefined) frame.css[cssNameOf(key)] = text;
      };
      if (iterate !== undefined && iterate !== null) {
        for (const one of each({ [Symbol.iterator]: () => apply(iterate, given, []) })) {
          if (one !== null && one !== undefined && typeof one !== 'object' && typeof one !== 'function') wrong('a keyframe has to be an object');
          const source = one ?? {};
          const { composite, easing, offset } = source;
          const frame = {
            offset: null, at: null, css: create(null),
            composite: composite === undefined ? 'auto' : compositeOf(composite), easing: easing === undefined ? 'linear' : `${easing}`,
          };
          frame.offset = offsetOf(offset);
          for (const key of each(animated(source))) read(frame, key, `${source[key]}`);
          listPush(frames, frame);
        }
      } else {
        const { composite, easing, offset } = given;
        const composites = composite === undefined ? [] : listOf(composite, compositeOf);
        const curves = easing === undefined ? [] : listOf(easing, (e) => `${e}`);
        const offsets = offset === undefined ? [] : listOf(offset, offsetOf);
        const byPlace = new Map();
        for (const key of each(animated(given))) {
          const values = listOf(given[key], (v) => `${v}`);
          listEach(values, (value, i) => {
            const at = values.length === 1 ? 1 : i / (values.length - 1);
            let frame = byPlace.get(at);
            if (frame === undefined) byPlace.set(at, frame = { offset: null, at, css: create(null), composite: 'auto', easing: 'linear' });
            read(frame, key, value);
          });
        }
        listAdd(frames, ...each(listSort([...each(byPlace.values())], (a, b) => a.at - b.at)));
        listEach(frames, (frame, i) => {
          frame.offset = offsets[i] ?? null;
          if (curves.length > 0) frame.easing = curves[i % curves.length];
          if (composites.length > 0) frame.composite = composites[i % composites.length];
        });
        places = listSome(offsets, (o) => o !== null);
        for (const unused of each(listSlice(curves, frames.length))) easingOf(unused);
      }
      let last = 0;
      for (const { offset } of each(frames)) {
        if (offset === null) continue;
        if (!(offset >= last && offset <= 1)) wrong('the offsets of keyframes have to go up from 0 to 1');
        last = offset;
      }
      for (const frame of each(frames)) frame.easing = easingOf(frame.easing).text;
      if (places) spread(frames);
      return frames;
    };
    const pseudoOf = (value) => {
      if (value === null || value === undefined) return null;
      const text = `${value}`;
      const found = /^::?(before|after|first-letter|first-line)$|^::(marker|backdrop|selection|placeholder|file-selector-button|details-content|view-transition(?:-[a-z-]+\([^()]*\))?|(?:highlight|part)\([^()]*\))$/i.exec(text);
      if (found === null) fail('SyntaxError', `'${text}' is not a pseudo-element`);
      return `::${(found[1] ?? found[2]).toLowerCase()}`;
    };

    // ----- effects -----

    // The state of an effect and of an animation, out of reach for the page.
    let effectState;
    let state;
    class AnimationEffect {
      #e;
      constructor(key = undefined, e = undefined) { guardHeir(key); this.#e = e; }
      getTiming() { return inform(refreshed(this.#e).timing); }
      getComputedTiming() {
        const e = refreshed(this.#e);
        const { owner } = e;
        const timing = resolved(e);
        const localTime = owner === null ? null : timeOf(owner);
        const { progress, iteration } = momentOf(timing, localTime, owner?.rate ?? 1);
        return inform(timing, {
          duration: lengthOf(timing), fill: timing.fill === 'auto' ? 'none' : timing.fill,
          activeDuration: activeOf(timing), currentIteration: iteration, endTime: endOf(timing), localTime, progress, startTime: 0,
        });
      }
      updateTiming(options = undefined) {
        const e = refreshed(this.#e);
        e.timing = readTiming(e.timing, options ?? {});
        if (e.owner === null) return;
        if (e.owner.id !== 0) host.timing(e.target, e.owner.id, timingList(e));
        update(e.owner, false);
        push(e.owner);
      }
      static { effectState = (effect) => effect.#e; }
    }
    // What the host has set since.
    const refreshed = (e) => {
      if (e.owner !== null && e.owner.css !== null) refresh(e.owner);
      return e;
    };
    const timingList = (e) => {
      const t = resolved(e);
      return [t.delay, t.endDelay, lengthOf(t), t.iterations, t.iterationStart, DIRECTIONS.indexOf(t.direction),
        t.fill === 'auto' ? 0 : FILLS.indexOf(t.fill), t.easing, e.iterationComposite === 'accumulate'];
    };
    const frameList = (e) => listFlatMap(framesOf(e), (f) => [f.at, f.easing, f.composite === 'auto' ? 3 : COMPOSITES.indexOf(f.composite),
      listMap(Object.entries(f.css), ({ 0: name, 1: value }) => `${name}: ${value};`).join(' ')]);
    // Those of a style sheet are asked for when script wants to see them.
    const framesOf = (e) => {
      if (e.frames !== null) return e.frames;
      const list = host.frames(e.target, e.owner?.id ?? 0) ?? [];
      const frames = [];
      for (let i = 0; i < list.length; i += 4) {
        const css = create(null);
        for (const { 0: name, 1: { 0: value } } of each(parseDeclarations(list[i + 3]))) css[name] = value;
        listPush(frames, { offset: list[i], at: list[i], easing: list[i + 1], composite: COMPOSITES[list[i + 2]] ?? 'auto', css });
      }
      return frames;
    };
    const reframe = (e) => {
      if (e.owner !== null && e.owner.id !== 0) host.keyframes(e.target, e.owner.id, frameList(e), COMPOSITES.indexOf(e.composite));
    };
    // The effect goes to another element: for the host that is another one.
    const retarget = (e, change) => {
      const { owner } = e;
      if (owner !== null) leaveHost(owner);
      change();
      if (owner !== null) push(owner);
    };
    class KeyframeEffect extends AnimationEffect {
      constructor(target, keyframes = undefined, options) {
        if (target === only) return void super(heir, keyframes);
        need(arguments, 1);
        let e;
        if (arguments.length === 1 && target instanceof KeyframeEffect) {
          const from = effectState(target);
          e = { ...from, owner: null, timing: { ...from.timing }, frames: listMap(framesOf(from), (f) => ({ ...f, css: assign(create(null), f.css) })) };
        } else {
          need(arguments, 2);
          if (target !== null && target !== undefined && !isElement(target)) wrong("parameter 1 is not of type 'Element'");
          e = { target: target ?? null, pseudo: null, composite: 'replace', iterationComposite: 'replace', timing: initialTiming(), owner: null, frames: null };
          if (typeof options === 'object' && options !== null || typeof options === 'function') {
            e.timing = readTiming(e.timing, options);
            if (options.composite !== undefined) e.composite = oneOf(COMPOSITES, options.composite, 'composite operation');
            if (options.iterationComposite !== undefined) {
              e.iterationComposite = oneOf(['replace', 'accumulate'], options.iterationComposite, 'composite operation');
            }
            e.pseudo = pseudoOf(options.pseudoElement);
          } else if (options !== undefined && options !== null) e.timing.duration = positive(options);
          e.frames = readFrames(keyframes);
        }
        super(heir, e);
      }
      get target() { return effectState(this).target; }
      set target(v) {
        if (v !== null && v !== undefined && !isElement(v)) wrong("the value is not of type 'Element'");
        const e = effectState(this);
        if (e.target !== (v ?? null)) retarget(e, () => { e.target = v ?? null; });
      }
      get pseudoElement() { return effectState(this).pseudo; }
      set pseudoElement(v) {
        const e = effectState(this);
        const pseudo = pseudoOf(v);
        if (e.pseudo !== pseudo) retarget(e, () => { e.pseudo = pseudo; });
      }
      get composite() { return effectState(this).composite; }
      set composite(v) {
        const e = effectState(this);
        if (!COMPOSITES.includes(`${v}`)) return;
        e.frames = framesOf(e);
        e.composite = `${v}`;
        reframe(e);
      }
      get iterationComposite() { return effectState(this).iterationComposite; }
      set iterationComposite(v) {
        const e = effectState(this);
        if (v !== 'replace' && v !== 'accumulate') return;
        e.iterationComposite = v;
        if (e.owner !== null && e.owner.id !== 0) host.timing(e.target, e.owner.id, timingList(e));
      }
      getKeyframes() {
        return listMap(framesOf(effectState(this)), (f) => {
          const out = inform({ offset: f.offset, computedOffset: f.at, easing: f.easing, composite: f.composite });
          for (const name in f.css) out[scriptNameOf(name)] = f.css[name];
          return out;
        });
      }
      setKeyframes(keyframes) {
        need(arguments, 1);
        const e = effectState(this);
        e.frames = readFrames(keyframes);
        reframe(e);
      }
    }

    // ----- timelines -----

    let originOf;
    class AnimationTimeline {
      #origin;
      // Without an origin, it is that of a document nobody sees.
      constructor(key = undefined, origin = undefined) { guardHeir(key); this.#origin = origin; }
      get currentTime() { return this.#origin === null ? null : host.time() - this.#origin; }
      get duration() { return this.#origin === null ? null : null; }
      static { originOf = (timeline) => timeline.#origin; }
    }
    class DocumentTimeline extends AnimationTimeline {
      constructor(options = undefined, key) { super(heir, key === only ? null : finite(options?.originTime ?? 0)); }
    }
    // Keep progress as a fraction until it crosses the script boundary.
    class CSSUnitValue {
      #unit;
      constructor(value, unit) {
        this.value = finite(value);
        this.#unit = oneOf(['percent', 'px', 'number', 'ms', 's'], unit, 'unit');
      }
      get unit() { return this.#unit; }
      toString() { return this.value + (this.#unit === 'percent' ? '%' : this.#unit === 'number' ? '' : this.#unit); }
    }
    const percent = (fraction) => new CSSUnitValue(Math.round(fraction * 1e8) / 1e6, 'percent');
    const scrollLines = new WeakMap();
    const driven = (a) => scrollLines.has(a?.timeline);
    const sample = (timeline, id = 0, start = 0) => {
      const { node, text } = scrollLines.get(timeline);
      if (node === null) return null;
      const at = host.scrollTimeline(node, id, text, start);
      // CSS keeps the last frame in the active interval at the scroll limit.
      return at === 1 - 1e-8 ? 1 : at ?? null;
    };
    class ScrollTimeline extends AnimationTimeline {
      constructor(options = undefined, key) {
        super(heir, null);
        const view = key === only;
        const given = options?.axis;
        const axis = oneOf(['block', 'inline', 'x', 'y'], given === undefined ? 'block' : given, 'axis');
        const supplied = view ? options?.subject : options?.source;
        const source = supplied === undefined ? (view ? null : document.scrollingElement) : supplied;
        if (source !== null && !isElement(source)) wrong('expected an Element');
        let text = 'scroll(' + (source === document.scrollingElement ? 'root' : 'self') + ' ' + axis + ')';
        if (view) {
          const inset = options?.inset ?? 'auto';
          if (isArray(inset) && inset.length > 2) wrong('too many view insets');
          const value = isArray(inset) ? inset.join(' ') : String(inset);
          text = 'view(' + axis + ' ' + value + ')';
          if (value.length > 1024 || (value !== 'auto' && !CSS.supports('animation-timeline', text))) wrong('invalid view inset');
        }
        scrollLines.set(this, { node: source, axis, text });
      }
      get source() { return scrollLines.get(this).node; }
      get axis() { return scrollLines.get(this).axis; }
      get duration() { return percent(1); }
      get currentTime() {
        const at = sample(this);
        return at === null ? null : percent(at);
      }
    }
    class ViewTimeline extends ScrollTimeline {
      constructor(options = undefined) { super(options, only); }
      get subject() { return scrollLines.get(this).node; }
      get source() { return this.subject?.isConnected ? host.scrollTimeline(this.subject) ?? null : null; }
    }
    const documentTimeline = new DocumentTimeline();
    const timelines = new WeakMap(each([[document, documentTimeline]]));
    const timelineOf = (doc) => {
      let timeline = timelines.get(doc);
      if (timeline === undefined) timelines.set(doc, timeline = new DocumentTimeline(undefined, only));
      return timeline;
    };
    const nowOf = (a) => {
      if (!driven(a)) return a.timeline?.currentTime ?? null;
      const at = sample(a.timeline);
      return at === null ? null : at * endTimeOf(a);
    };
    const exposed = (a, time) => driven(a) && time !== null ? percent(time / (endTimeOf(a) || 1)) : time;
    const resolved = (e) => driven(e.owner) && e.timing.duration === 'auto' ? { ...e.timing, duration: 1000 } : e.timing;

    // ----- animations -----

    const AnimationPlaybackEvent = eventClass('AnimationPlaybackEvent', Event, { currentTime: null, timelineTime: null });
    // The number of an animation -> it, or a weak reference if it never ends:
    // then it lives as long as its element.
    const known = new Map();
    const ofElement = new WeakMap();
    let lastId = 0;
    let prune = 64;
    const byId = (id) => {
      const found = known.get(id);
      return found instanceof WeakRef ? found.deref() : found;
    };
    const register = (a) => {
      const { target, timing } = a.effect;
      if (!driven(a) && a.css === null && (a.pending !== null || (stateOf(a) === 'running' && endOf(timing) !== Infinity))) return void known.set(a.id, a.self);
      let all = ofElement.get(target);
      if (all === undefined) ofElement.set(target, all = new Set());
      // One that was removed stays only as long as script has it.
      if (a.replaced === 'removed') all.delete(a.self);
      else all.add(a.self);
      known.set(a.id, new WeakRef(a.self));
      if (known.size < prune) return;
      for (const id of each([...each(known.keys())])) {
        if (byId(id) !== undefined) continue;
        known.delete(id);
        if (moves) host.drop(null, id);
      }
      prune = 2 * known.size + 64;
    };
    const leaveHost = (a) => {
      clearTimeout(a.timer);
      if (a.id === 0) return;
      known.delete(a.id);
      ofElement.get(a.effect?.target)?.delete(a.self);
      if (moves) host.drop(a.effect?.target, a.id);
      a.id = 0;
    };

    // A difference of two times on the clock without what only comes from how
    // large those are: whole nanoseconds, as the styles calculate.
    const exact = (ms) => (Math.abs(ms) < 1e9 ? Math.round(ms * 1e6) / 1e6 + 0 : ms);
    const currentOf = (a, hold = a.hold) => {
      if (hold !== null) return hold;
      const now = nowOf(a);
      return now === null || a.start === null ? null : exact((now - a.start) * a.rate);
    };
    const timeOf = (a) => currentOf(a);
    const endTimeOf = (a) => (a.effect === null ? 0 : endOf(resolved(a.effect)));
    const effective = (a) => a.nextRate ?? a.rate;
    const stateOf = (a) => {
      const time = timeOf(a);
      if (time === null && a.start === null && a.pending === null) return 'idle';
      if (a.pending === 'pause' || (a.start === null && a.pending !== 'play')) return 'paused';
      const rate = effective(a);
      return time !== null && ((rate > 0 && time >= endTimeOf(a)) || (rate < 0 && time <= 0)) ? 'finished' : 'running';
    };
    // Whether it does something now, or will.
    const isRelevant = (a) => {
      const playing = stateOf(a);
      if (playing === 'idle' || a.effect === null) return false;
      const { phase, progress } = momentOf(resolved(a.effect), timeOf(a), effective(a));
      return progress !== null || (playing !== 'finished' && (phase === 'before' ? effective(a) > 0 || playing === 'paused'
        : phase === 'active' || (phase === 'after' && effective(a) < 0)));
    };
    // Where it stands, for the host: also with a start, if it does not move.
    const heldAt = (a) => (a.start === null ? a.hold : a.rate === 0 ? currentOf(a) : null);
    // One that the host was about to begin begins here, as script has changed it.
    const claim = (a) => {
      if (!a.byHost) return;
      a.byHost = false;
      waiting.add(a);
      askFrame();
    };
    // Has the host show what is here.
    const push = (a) => {
      claim(a);
      clearTimeout(a.timer);
      const { effect } = a;
      if (a.css !== null && a.id !== 0) {
        if (stateOf(a) === 'idle') return leaveHost(a);
        return host.clock(effect.target, a.id, hostStart(a), heldAt(a), a.rate);
      }
      const hold = heldAt(a);
      if (effect === null || effect.target === null || scrollLines.get(a.timeline)?.node === null || (a.replaced === 'removed' && !moves) || stateOf(a) === 'idle' || a.timeline === null
        || (!driven(a) && stateOf(a) === 'finished' && !isRelevant(a))) leaveHost(a);
      else if (a.id === 0) {
        a.id = moves ? host.start(effect.target, effect.pseudo ?? '', frameList(effect), timingList(effect),
          COMPOSITES.indexOf(effect.composite), hostStart(a), hold, a.rate) ?? 0 : ++lastId;
        if (moves && a.id !== 0 && a.replaced === 'persisted') host.persist(effect.target, a.id);
      } else if (moves) host.clock(effect.target, a.id, hostStart(a), hold, a.rate);
      if (moves && a.id !== 0 && driven(a) && a.start !== null && a.rate !== 0) sample(a.timeline, a.id, a.start);
      if (a.id !== 0) register(a);
      if (driven(a)) return;
      if ((moves && a.id !== 0) || stateOf(a) !== 'running' || a.pending !== null || a.rate === 0) return;
      // Without a host that knows when it is over.
      const left = a.rate > 0 ? (endTimeOf(a) - timeOf(a)) / a.rate : timeOf(a) / -a.rate;
      if (left !== Infinity) a.timer = setTimeout(() => askFrame(ended.add(a)), Math.min(left, 0x7fffffff));
    };
    const hostStart = (a) => (driven(a) || a.start === null || a.timeline === null ? null : a.start + (originOf(a.timeline) ?? 0));
    // What the host knows about one of a style sheet.
    const refresh = (a) => {
      if (a.css === null || a.id === 0) return a;
      const info = host.info(a.effect.target, a.id);
      if (info === undefined) {
        // One that has ended stays so.
        if (a.byHost) {
          unwait(a);
          refuse(a.ready);
          a.ready = newPromise(true);
        }
        if (stateOf(a) !== 'finished') a.start = a.hold = null;
        a.id = 0;
        return a;
      }
      const { 0: start, 1: time, 2: rate, 3: playing, 4: delay, 5: endDelay, 6: duration, 7: iterations, 8: iterationStart, 9: direction, 10: fill, 11: easing, 12: waits } = info;
      a.rate = rate;
      a.start = start === null ? null : start - (a.timeline === null ? 0 : originOf(a.timeline) ?? 0);
      a.hold = start === null || playing === 3 ? time : null;
      if (waits && a.pending === null) {
        a.pending = 'play';
        a.byHost = true;
        a.ready = newPromise();
        waiting.add(a);
        askFrame();
      } else if (!waits && a.byHost) settleReady(a);
      if (a.effect !== null) {
        a.effect.timing = { delay, direction: DIRECTIONS[direction], duration, easing: easingOf(easing).text, endDelay, fill: FILLS[fill], iterationStart, iterations };
      }
      return a;
    };

    // ----- promises, events and frames -----

    // Made when script asks for one. `over` is how it is to end.
    const promiseOf = (p, self) => {
      if (p.promise === null) {
        p.promise = new Promise((resolve, reject) => { p.resolve = resolve; p.reject = reject; });
        whenSettled(p.promise, undefined, () => {});
        if (p.over) p.resolve(self);
      }
      return p.promise;
    };
    const newPromise = (over = false) => ({ promise: null, resolve: null, reject: null, over });
    const fulfil = (p, self) => {
      p.over = true;
      p.resolve?.(self);
    };
    const refuse = (p) => p.reject?.(new DOMException('the animation was canceled', 'AbortError'));

    // To be readied with the next frame, and events to be fired then.
    const waiting = new Set();
    const ended = new Set();
    let events = [];
    let asked = false;
    let again = false;
    let fallback = 0;
    const frame = () => {
      if (!asked) return;
      clearTimeout(fallback);
      const all = [...each(waiting)];
      waiting.clear();
      for (const a of each(all)) {
        // What is in no window is not shown and has to wait.
        const { target = null } = a.effect ?? {};
        if (a.byHost) {
          // That one begins when the host says so.
          refresh(a);
          if (a.byHost) again = waiting.add(a) !== undefined;
        } else if (target === null || target.ownerDocument === document) ready(a);
        else waiting.add(a);
      }
      const over = [...each(ended)];
      ended.clear();
      for (const a of each(over)) settle(a);
      replaceOld();
    };
    // The events come after the promises, so this is a call of its own.
    const flush = () => {
      asked = false;
      const due = events;
      events = [];
      listSort(due, (a, b) => a.when - b.when);
      for (const { a, type, currentTime, timelineTime } of each(due)) {
        dispatch(a.self, new AnimationPlaybackEvent(type, { currentTime, timelineTime }), true);
      }
      if (!again) return;
      // Without the clock: if there are no frames, it does not begin either.
      again = false;
      if (asked) return;
      asked = true;
      host.nextFrame(frame, flush);
    };
    const askFrame = () => {
      if (asked) return;
      asked = true;
      host.nextFrame(frame, flush);
      // A page that nobody sees has no frames.
      fallback = setTimeout(() => {
        frame();
        queueMicrotask(flush);
      }, 100);
    };
    const announce = (a, type, currentTime) => {
      const timelineTime = nowOf(a);
      listPush(events, { a, type, currentTime: exposed(a, currentTime), timelineTime: exposed(a, timelineTime), when: timelineTime ?? -Infinity });
      askFrame();
    };

    const takeRate = (a) => {
      if (a.nextRate === null) return;
      a.rate = a.nextRate;
      a.nextRate = null;
    };
    const unwait = (a) => {
      a.pending = null;
      a.byHost = false;
      waiting.delete(a);
    };
    const ready = (a) => {
      const now = nowOf(a);
      if ((now === null && !driven(a)) || a.pending === null) return;
      if (a.pending === 'play') {
        if (a.hold !== null) {
          takeRate(a);
          a.start = a.rate === 0 ? now : now - a.hold / a.rate;
          if (a.rate !== 0) a.hold = null;
        } else if (a.start !== null && a.nextRate !== null) {
          const time = exact((now - a.start) * a.rate);
          takeRate(a);
          if (a.rate === 0) a.hold = time;
          a.start = a.rate === 0 ? now : now - time / a.rate;
        }
      } else {
        if (a.start !== null && a.hold === null) a.hold = exact((now - a.start) * a.rate);
        takeRate(a);
        a.start = null;
      }
      unwait(a);
      fulfil(a.ready, a.self);
      update(a, false);
      push(a);
    };
    // "Update an animation's finished state."
    const update = (a, didSeek, sync = false) => {
      const now = nowOf(a);
      const time = didSeek ? timeOf(a) : currentOf(a, a.start === null ? a.hold : null);
      if (!driven(a) && time !== null && a.start !== null && a.pending === null) {
        const end = endTimeOf(a);
        if (a.rate > 0 && time >= end) a.hold = didSeek ? time : a.previous === null ? end : Math.max(a.previous, end);
        else if (a.rate < 0 && time <= 0) a.hold = didSeek ? time : a.previous === null ? 0 : Math.min(a.previous, 0);
        else if (a.rate !== 0 && now !== null) {
          if (didSeek && a.hold !== null) a.start = now - a.hold / a.rate;
          a.hold = null;
        }
      }
      a.previous = timeOf(a);
      const finished = stateOf(a) === 'finished';
      if (finished && !a.finished.over) {
        if (sync) finishNow(a);
        else if (!a.finishing) {
          a.finishing = true;
          queueMicrotask(() => { if (a.finishing) finishNow(a); });
        }
      }
      if (!finished && a.finished.over) a.finished = newPromise();
    };
    const finishNow = (a) => {
      a.finishing = false;
      if (stateOf(a) !== 'finished') return;
      fulfil(a.finished, a.self);
      announce(a, 'finish', timeOf(a));
    };
    // One that may have come to its end.
    const settle = (a) => {
      update(a, false);
      if (a.finishing) finishNow(a);
      if (!a.byHost) push(a);
    };

    const covers = (set, name) => {
      for (let at = name.length; at > 0; at = name.lastIndexOf('-', at - 1)) if (set.has(name.slice(0, at))) return true;
      return false;
    };
    const remove = (a) => {
      a.replaced = 'removed';
      announce(a, 'remove', timeOf(a));
      push(a);
    };
    // Those that ended and are hidden by others that ended after them go. A
    // host that moves them finds that out itself.
    const replaceOld = () => {
      if (moves) return;
      const byTarget = new Map();
      const removed = [];
      const all = listMap(listFilter(listMap([...each(known.keys())], byId), Boolean), state);
      if (all.length < 2) return;
      for (const a of each(listSort(all, (x, y) => y.serial - x.serial))) {
        const e = a.effect;
        if (a.css !== null || e === null || e.target === null || a.timeline === null || stateOf(a) !== 'finished' || !isRelevant(a)) continue;
        let of = byTarget.get(e.target);
        if (of === undefined) byTarget.set(e.target, of = create(null));
        const above = of[e.pseudo ?? ''] ??= new Set();
        const names = listFlatMap(e.frames, (f) => Object.keys(f.css));
        if (a.replaced === 'active' && listEvery(names, (name) => covers(above, name))) {
          listUnshift(removed, a);
        } else for (const name of each(names)) above.add(name);
      }
      listEach(removed, remove);
    };

    const seek = (a, time) => {
      const now = nowOf(a);
      if (a.hold !== null || a.start === null || now === null || a.rate === 0) a.hold = time;
      else a.start = now - time / a.rate;
      if (now === null) a.start = null;
      a.previous = null;
    };
    const play = (a, rewind) => {
      if (driven(a) && a.start === null && a.hold === null && effective(a) !== 0) {
        takeRate(a);
        a.start = a.rate < 0 ? endTimeOf(a) : 0;
        a.ready = newPromise();
        a.pending = 'play';
        waiting.add(a);
        askFrame();
        return;
      }
      const aborted = a.pending === 'pause';
      const time = timeOf(a);
      const end = endTimeOf(a);
      const rate = effective(a);
      let to = null;
      if (rewind && rate >= 0 && (time === null || time < 0 || time >= end)) to = 0;
      else if (rewind && rate < 0 && (time === null || time <= 0 || time > end)) {
        if (end === Infinity) fail('InvalidStateError', 'an endless animation has no end to start from');
        to = end;
      } else if (rate === 0 && time === null) to = 0;
      if (to !== null) {
        a.hold = to;
        a.start = null;
      } else if (a.hold !== null) a.start = null;
      const kept = a.pending !== null;
      if (kept) unwait(a);
      if (a.hold === null && !aborted && a.nextRate === null) return;
      if (!kept) a.ready = newPromise();
      a.pending = 'play';
      if (a.replaced === 'removed') {
        a.replaced = 'active';
        leaveHost(a);
      }
      waiting.add(a);
      askFrame();
      update(a, false);
    };
    const settleReady = (a) => {
      if (a.pending === null) return;
      unwait(a);
      fulfil(a.ready, a.self);
    };
    // What happens to one of a style sheet begins with what the host knows.
    const own = (animation) => refresh(state(animation));
    let serial = 0;
    const initial = (self, css) => ({
      self, css, id: 0, label: '', effect: null, effectObject: null, timeline: null, start: null, hold: null, previous: null,
      rate: 1, nextRate: null, pending: null, byHost: false, ready: newPromise(true), finished: newPromise(), finishing: false,
      replaced: 'active', timer: 0, serial: ++serial,
    });
    const attach = (a, effect) => {
      a.effectObject = effect;
      a.effect = effect === null ? null : effectState(effect);
      if (effect === null) return;
      const { owner } = a.effect;
      if (owner !== null && owner !== a) owner.self.effect = null;
      a.effect.owner = a;
    };
    class Animation extends EventTarget {
      #a;
      constructor(effect = null, timeline = documentTimeline) {
        super();
        if (effect === heir) {
          this.#a = initial(this, timeline);
          return;
        }
        if (effect !== null && !(effect instanceof AnimationEffect)) wrong("parameter 1 is not of type 'AnimationEffect'");
        if (timeline !== null && !(timeline instanceof AnimationTimeline)) wrong("parameter 2 is not of type 'AnimationTimeline'");
        const a = this.#a = initial(this, null);
        a.timeline = timeline;
        attach(a, effect);
      }
      static { state = (animation) => animation.#a; }
      get id() { return this.#a.label; }
      set id(v) { this.#a.label = `${v}`; }
      get effect() { return this.#a.effectObject; }
      set effect(v) {
        v ??= null;
        if (v !== null && !(v instanceof AnimationEffect)) wrong("the value is not of type 'AnimationEffect'");
        const a = own(this);
        if (a.effectObject === v) return;
        const old = a.effect;
        leaveHost(a);
        if (old !== null) old.owner = null;
        // From here on, it is one like those of script.
        if (a.css !== null && old !== null && old.frames === null) old.frames = [];
        a.css = null;
        attach(a, v);
        update(a, false);
        push(a);
      }
      get timeline() { return this.#a.timeline; }
      set timeline(v) {
        v ??= null;
        if (v !== null && !(v instanceof AnimationTimeline)) wrong("the value is not of type 'AnimationTimeline'");
        const a = own(this);
        if (a.timeline === v) return;
        const time = timeOf(a);
        const changeDriver = driven(a) || scrollLines.has(v);
        a.timeline = v;
        if (changeDriver && a.id !== 0 && a.effect !== null) host.timing(a.effect.target, a.id, timingList(a.effect));
        if (driven(a) && a.start !== null) a.start = 0;
        if (v === null) {
          if (a.start !== null) a.hold = a.start = null;
          else if (time !== null) a.hold = time;
        } else if (a.start !== null) a.hold = null;
        if (a.pending !== null) askFrame(waiting.add(a));
        update(a, false);
        push(a);
      }
      get startTime() { const a = own(this); return exposed(a, a.start); }
      set startTime(v) {
        const start = v === null || v === undefined ? null : finite(v);
        const a = own(this);
        if (start !== null && nowOf(a) === null) a.hold = null;
        const time = timeOf(a);
        takeRate(a);
        a.start = start;
        if (start === null) a.hold = time;
        else a.hold = a.rate === 0 ? time : null;
        settleReady(a);
        update(a, true);
        push(a);
      }
      get currentTime() { const a = own(this); return exposed(a, timeOf(a)); }
      set currentTime(v) {
        const a = own(this);
        if (v === null || v === undefined) return void (timeOf(a) !== null && wrong('the current time cannot be taken away'));
        const time = finite(v);
        seek(a, time);
        if (a.pending === 'pause') {
          a.hold = time;
          takeRate(a);
          a.start = null;
          settleReady(a);
        }
        update(a, true);
        push(a);
      }
      get playbackRate() { return own(this).rate; }
      set playbackRate(v) {
        const rate = finite(v);
        const a = own(this);
        a.nextRate = null;
        const time = timeOf(a);
        a.rate = rate;
        if (time === null) return;
        // A seek without the check for a new start.
        seek(a, time);
        if (a.pending === 'pause') {
          a.start = null;
          a.hold = time;
          settleReady(a);
        }
        update(a, true);
        push(a);
      }
      get playState() { return stateOf(own(this)); }
      get replaceState() { return this.#a.replaced; }
      get pending() { return own(this).pending !== null; }
      get overallProgress() {
        const a = own(this);
        const time = timeOf(a);
        if (time === null || a.effect === null) return null;
        const end = endTimeOf(a);
        return end === 0 ? (time < 0 ? 0 : 1) : end === Infinity ? 0 : Math.min(Math.max(time / end, 0), 1);
      }
      get ready() { return #a in this ? promiseOf(this.#a.ready, this) : Promise.reject(new TypeError('not an animation')); }
      get finished() {
        if (!(#a in this)) return Promise.reject(new TypeError('not an animation'));
        const a = own(this);
        if (a.css !== null) update(a, false);
        return promiseOf(a.finished, this);
      }
      play() {
        const a = own(this);
        play(a, true);
        push(a);
      }
      pause() {
        const a = own(this);
        if (a.pending === 'pause' || stateOf(a) === 'paused') return;
        if (timeOf(a) === null) {
          if (a.rate < 0 && endTimeOf(a) === Infinity) fail('InvalidStateError', 'an endless animation has no end to start from');
          a.hold = a.rate >= 0 ? 0 : endTimeOf(a);
        }
        if (a.pending === null) a.ready = newPromise();
        a.pending = 'pause';
        a.byHost = false;
        waiting.add(a);
        askFrame();
        update(a, false);
        push(a);
      }
      reverse() {
        const a = own(this);
        if (nowOf(a) === null) fail('InvalidStateError', 'the animation has no timeline that runs');
        const before = a.nextRate;
        a.nextRate = -effective(a);
        try {
          play(a, true);
        } catch (e) {
          a.nextRate = before;
          throw e;
        }
        push(a);
      }
      updatePlaybackRate(v) {
        need(arguments, 1);
        const rate = finite(v);
        const a = own(this);
        const before = stateOf(a);
        a.nextRate = rate;
        if (a.pending !== null) return void (a.byHost && push(a));
        if (before === 'idle' || before === 'paused') takeRate(a);
        else if (before === 'finished') {
          const now = nowOf(a);
          const time = currentOf(a, a.start === null ? a.hold : null);
          a.start = rate === 0 || time === null ? now : now - time / rate;
          takeRate(a);
          update(a, false);
        } else play(a, false);
        push(a);
      }
      finish() {
        const a = own(this);
        const rate = effective(a);
        const end = endTimeOf(a);
        if (rate === 0 || (rate > 0 && end === Infinity)) fail('InvalidStateError', 'the animation has no end');
        takeRate(a);
        const limit = rate > 0 ? end : 0;
        seek(a, limit);
        const now = nowOf(a);
        if (a.start === null && now !== null) a.start = now - limit / a.rate;
        if (a.pending !== null && a.start !== null) {
          if (a.pending === 'pause') a.hold = null;
          settleReady(a);
        }
        update(a, true, true);
        push(a);
      }
      cancel() {
        const a = own(this);
        if (stateOf(a) !== 'idle') {
          if (a.pending !== null) {
            unwait(a);
            takeRate(a);
            refuse(a.ready);
          }
          a.ready = newPromise(true);
          if (!a.finished.over) refuse(a.finished);
          a.finished = newPromise();
          a.finishing = false;
          announce(a, 'cancel', null);
        }
        a.start = a.hold = a.previous = null;
        push(a);
      }
      persist() {
        const a = this.#a;
        if (a.replaced === 'persisted') return;
        a.replaced = 'persisted';
        push(a);
        if (moves && a.id !== 0) host.persist(a.effect.target, a.id);
      }
      commitStyles() {
        const a = own(this);
        const e = a.effect;
        if (e === null || e.target === null) return;
        const { target } = e;
        if (e.pseudo !== null || !/^http:\/\/www\.w3\.org\/(?:1999\/xhtml|2000\/svg|1998\/Math\/MathML)$/.test(target.namespaceURI)) {
          fail('NoModificationAllowedError', 'the target has no style attribute');
        }
        if (!target.isConnected || native.computed(target, 'display') === 'none') fail('InvalidStateError', 'the target is not rendered');
        const list = a.id === 0 ? undefined : host.commit(target, a.id);
        if (list === undefined) return;
        const style = styleOf(target);
        for (let i = 0; i < list.length; i += 2) style.setProperty(list[i], list[i + 1]);
      }
    }
    defineHandlers([Animation.prototype], ['finish', 'cancel', 'remove']);
    class CSSAnimation extends Animation {
      get animationName() { return state(this).css; }
    }
    class CSSTransition extends Animation {
      get transitionProperty() { return state(this).css; }
    }
    for (const cls of each([AnimationEffect, KeyframeEffect, AnimationTimeline, DocumentTimeline, ScrollTimeline, ViewTimeline, CSSUnitValue, Animation, CSSAnimation, CSSTransition])) tag(cls);

    // An animation of a style sheet that script sees for the first time.
    const adoptOne = (id, node, pseudo, kind, name) => {
      const animation = new (kind === 1 ? CSSAnimation : CSSTransition)(heir, name);
      const a = state(animation);
      a.id = id;
      a.timeline = documentTimeline;
      attach(a, new KeyframeEffect(only, {
        target: node, pseudo: pseudo === '' ? null : pseudo, composite: 'replace', iterationComposite: 'replace', timing: initialTiming(), owner: null, frames: null,
      }));
      refresh(a);
      a.previous = timeOf(a);
      a.finished.over = stateOf(a) === 'finished';
      register(a);
      return animation;
    };
    // Those that count, in the order in which they are applied. `fits` chooses
    // among the targets.
    const find = (node, below, fits) => {
      const out = [];
      const list = moves ? host.list(node, below) : [];
      for (let i = 0; i < list.length; i += 5) {
        const found = byId(list[i]) ?? (list[i + 3] === 0 || list[i + 1] === null ? undefined : adoptOne(...each(listSlice(list, i, i + 5))));
        if (found !== undefined && state(found).css !== null) listPush(out, found);
      }
      const own = listSort(listFilter(listMap([...each(known.keys())], byId), (x) => x !== undefined && state(x).css === null), (x, y) => state(x).serial - state(y).serial);
      for (const x of each(own)) if (isRelevant(state(x)) && state(x).replaced !== 'removed') listPush(out, x);
      return listFilter(out, (x) => fits(state(x).effect));
    };
    // The host says that something happened to it.
    const reported = (id) => {
      const animation = byId(Math.abs(id));
      if (animation === undefined) return;
      const a = state(animation);
      // A number below zero: it has been removed.
      if (id < 0) return void (a.replaced === 'active' && remove(a));
      if (a.css !== null) {
        const before = stateOf(a);
        refresh(a);
        if (stateOf(a) === 'idle' && before !== 'idle') {
          if (!a.finished.over) refuse(a.finished);
          a.finished = newPromise();
          announce(a, 'cancel', null);
          return;
        }
      }
      settle(a);
    };
    internals.animations = {
      byId,
      reported(ids) {
        if (ids === undefined) return flush();
        listEach(ids, reported);
        frame();
      },
      animate(element, keyframes, options) {
        const effect = new KeyframeEffect(element, keyframes, options);
        const given = typeof options === 'object' && options !== null ? options : {};
        const animation = new Animation(effect, given.timeline === undefined ? timelineOf(element.ownerDocument) : given.timeline);
        if (given.id !== undefined) animation.id = given.id;
        const a = state(animation);
        play(a, true);
        push(a);
        return animation;
      },
      of(element, options) {
        const below = !!options?.subtree;
        const pseudo = options?.pseudoElement === undefined ? null : pseudoOf(options.pseudoElement);
        return find(element, below || pseudo !== null, (e) => (e.target === element ? below || e.pseudo === pseudo
          : below && apply(contains, element, [e.target])));
      },
      in: (root) => find(root === document ? null : root, true, (e) => e.target.getRootNode() === root),
      timelineOf,
    };
    return {
      AnimationEffect, KeyframeEffect, AnimationTimeline, DocumentTimeline, ScrollTimeline, ViewTimeline, CSSUnitValue, Animation, CSSAnimation, CSSTransition, AnimationPlaybackEvent,
    };
  };
  const { contains } = Node.prototype;
  section('AnimationEffect KeyframeEffect AnimationTimeline DocumentTimeline ScrollTimeline ViewTimeline CSSUnitValue Animation CSSAnimation CSSTransition AnimationPlaybackEvent', animationParts);
  const animations = () => {
    the('Animation');
    return internals.animations;
  };
  define(Element.prototype, {
    animate(keyframes, options) {
      need(arguments, 1);
      return animations().animate(this, keyframes, options);
    },
    getAnimations(options) { return animations().of(this, options); },
  });
  for (const { prototype } of each([Document, ShadowRoot])) define(prototype, {
    getAnimations() { return isNode(this) ? animations().in(this) : need([], 1); },
  });
  define(Document.prototype, { get timeline() { return isNode(this) ? animations().timelineOf(this) : need([], 1); } });
