  // ===== prelude_highlights.js: CSS.highlights =====

  // Ranges that are painted as `::highlight()` says. What is registered goes to native code once
  // after a change, see highlights.rs.
  const { add: setAdd, delete: setDelete, has: setHas, clear: setClear, forEach: setEach, values: setValues, entries: setEntries } = Set.prototype;
  const { set: mapSet, get: mapGet, delete: mapDelete, has: mapHas, clear: mapClear, forEach: mapEach, keys: mapKeys, values: mapValues, entries: mapEntries } = Map.prototype;
  const { 0: setSize, 1: mapSize } = listMap([Set, Map], (cls) => getOwnPropertyDescriptor(cls.prototype, 'size').get);
  section('Highlight HighlightRegistry', () => {
    const registered = new Map();
    const { iterator: inOrder } = Symbol;
    let waits = false;
    const tell = () => {
      waits = false;
      const all = [];
      apply(mapEach, registered, [(highlight, name) => {
        // After those with the same priority.
        let at = all.length;
        while (at > 0 && all[at - 1][1].priority > highlight.priority) at--;
        listSplice(all, at, 0, [name, highlight]);
      }]);
      const { highlight: send } = rare(7);
      if (all.length === 0) send(true);
      for (let i = 0; i < all.length; i++) {
        const ids = [], points = [];
        apply(setEach, rangesOf(all[i][1]), [(range) => {
          const at = internals.rangeAt(range);
          if (typeof at === 'number') listPush(ids, at);
          else for (let k = 0; k < 4; k++) listPush(points, at[k]);
        }]);
        send(i === 0, all[i][0], ids, points);
      }
    };
    const changed = () => {
      if (waits) return;
      waits = true;
      queueMicrotask(tell);
    };
    // Those that are not registered may change without anyone hearing of it.
    const changedIn = () => {
      if (apply(mapSize, registered, []) > 0) changed();
    };
    let rangesOf;
    const checked = (range) => {
      if (internals.rangeAt?.(range) === undefined) throw new TypeError('this is not a range');
      return range;
    };
    class Highlight {
      #ranges = new Set(); #priority = 0; #type = 'highlight';
      static { rangesOf = (highlight) => highlight.#ranges; }
      constructor(...ranges) {
        for (let i = 0; i < ranges.length; i++) apply(setAdd, this.#ranges, [checked(ranges[i])]);
      }
      get priority() { return this.#priority; }
      set priority(v) {
        this.#priority = v | 0;
        changedIn();
      }
      get type() { return this.#type; }
      set type(v) {
        v = `${v}`;
        if (v === 'highlight' || v === 'spelling-error' || v === 'grammar-error') this.#type = v;
      }
      get size() { return apply(setSize, this.#ranges, []); }
      has(range) { return apply(setHas, this.#ranges, [range]); }
      add(range) {
        apply(setAdd, this.#ranges, [checked(range)]);
        changedIn();
        return this;
      }
      delete(range) {
        const had = apply(setDelete, this.#ranges, [range]);
        if (had) changedIn();
        return had;
      }
      clear() {
        apply(setClear, this.#ranges, []);
        changedIn();
      }
      forEach(f, self = undefined) { apply(setEach, this.#ranges, [(range) => apply(f, self, [range, range, this])]); }
      values() { return apply(setValues, this.#ranges, []); }
      entries() { return apply(setEntries, this.#ranges, []); }
    }
    const isHighlight = (v) => {
      try {
        return rangesOf(v) !== undefined;
      } catch {
        return false;
      }
    };
    class HighlightRegistry {
      constructor(key) { guard(key); }
      get size() { return apply(mapSize, registered, []); }
      get(name) { return apply(mapGet, registered, [`${name}`]); }
      has(name) { return apply(mapHas, registered, [`${name}`]); }
      set(name, highlight) {
        need(arguments, 2);
        name = `${name}`;
        if (!isHighlight(highlight)) throw new TypeError('this is not a Highlight');
        apply(mapSet, registered, [name, highlight]);
        changed();
        return this;
      }
      delete(name) {
        const had = apply(mapDelete, registered, [`${name}`]);
        if (had) changed();
        return had;
      }
      clear() {
        if (apply(mapSize, registered, []) > 0) changed();
        apply(mapClear, registered, []);
      }
      forEach(f, self = undefined) { apply(mapEach, registered, [(highlight, name) => apply(f, self, [highlight, name, this])]); }
      keys() { return apply(mapKeys, registered, []); }
      values() { return apply(mapValues, registered, []); }
      entries() { return apply(mapEntries, registered, []); }
    }
    for (const { 0: cls, 1: name } of each([[Highlight, 'values'], [HighlightRegistry, 'entries']])) {
      const value = cls.prototype[name];
      if (cls === Highlight) defineProperty(cls.prototype, 'keys', { value, writable: true, enumerable: true, configurable: true });
      defineProperty(cls.prototype, inOrder, { value, writable: true, configurable: true });
      tag(cls);
    }
    return { Highlight, HighlightRegistry, highlights: new HighlightRegistry(only) };
  });
  define(CSS, {
    get highlights() {
      the('HighlightRegistry');
      return values.highlights;
    },
  });
