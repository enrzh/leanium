  // ===== prelude_canvas.js: canvas 2D =====

  const { requestAnimationFrame: nextFrame } = window;
  // Few pages draw, so all of it is made on first use.
  const makeCanvas = () => {
    const lent = native.part(1);
    // ----- the buffer -----

    // What is drawn goes into `buffer`: the number of an operation, then its
    // arguments; see canvas.rs. Texts, paths and elements are in `others`,
    // named by their place.
    const SIZE = 8192;
    const buffer = new Float64Array(SIZE);
    let at = 0;
    let current = 0; // the canvas that the operations at the end are for
    let others = [];
    const { 0: SELECT, 1: SAVE, 2: RESTORE, 3: TRANSFORM, 4: RESET, 5: CLIP, 6: FILL, 7: STROKE } = [0, 1, 2, 3, 4, 5, 6, 7];
    const { 0: COLOR, 1: GRADIENT, 2: PATTERN, 3: ALPHA, 4: COMPOSITE, 5: SHADOW, 6: LINE, 7: SMOOTHING, 8: FILTER, 9: FONT } = [11, 13, 15, 17, 18, 19, 20, 21, 22, 23];
    const { 0: FILL_RECT, 1: STROKE_RECT, 2: CLEAR_RECT, 3: TEXT, 4: IMAGE } = [24, 25, 26, 27, 28];
    const { 0: BEGIN, 1: MOVE_TO, 2: LINE_TO, 3: QUAD_TO, 4: CUBIC_TO, 5: CLOSE, 6: RECT, 7: ARC, 8: ELLIPSE, 9: ARC_TO, 10: ROUND_RECT } = [40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 50];

    const flush = () => {
      if (at === 0) return;
      const list = others;
      const count = at;
      at = current = 0;
      others = [];
      lent.canvasFlush(buffer, count, list);
    };
    // Starts an operation. The caller adds its numbers, at most thirteen, and
    // must have converted them before, as that can run script.
    const put = (id, code) => {
      if (at > SIZE - 16 || others.length > 1000) flush();
      if (at === 0) lent.canvasPending();
      if (current !== id) {
        buffer[at] = SELECT;
        buffer[at + 1] = current = id;
        at += 2;
      }
      buffer[at++] = code;
    };
    // Before naming something in `others` for an operation yet to be started,
    // which must not flush then.
    const room = () => {
      if (at > SIZE - 128 || others.length > 900) flush();
    };
    const put2 = (id, code, a, b) => {
      put(id, code);
      buffer[at] = a;
      buffer[at + 1] = b;
      at += 2;
    };
    const put4 = (id, code, a, b, c, d) => {
      put(id, code);
      buffer[at] = a;
      buffer[at + 1] = b;
      buffer[at + 2] = c;
      buffer[at + 3] = d;
      at += 4;
    };
    const put6 = (id, code, a, b, c, d, e, f) => {
      put4(id, code, a, b, c, d);
      buffer[at] = e;
      buffer[at + 1] = f;
      at += 2;
    };
    const putAll = (id, code, numbers) => {
      put(id, code);
      for (let i = 0; i < numbers.length; i++) buffer[at++] = numbers[i];
    };
    const other = (value) => listPush(others, value) - 1;

    const finite = (...numbers) => listEvery(numbers, Number.isFinite);
    const sizeError = (why) => new DOMException(why, 'IndexSizeError');
    const illegalKey = (key) => { if (key !== only) throw new TypeError('Illegal constructor'); };

    // ----- colours, gradients, patterns -----

    const colors = new Map();
    // `[r, g, b, a, text]`, or undefined.
    const colorOf = (text, element) => {
      text = `${text}`;
      let color = colors.get(text);
      if (color !== undefined) return color;
      color = lent.canvasColor(text);
      if (color === undefined) {
        if (!/^\s*currentcolor\s*$/i.test(text)) return undefined;
        return lent.canvasColor(element && native.computed(element, 'color') || '#000');
      }
      if (colors.size >= 512) colors.clear();
      if (text.length < 100) colors.set(text, color);
      return color;
    };
    // A paint that is no colour has `changes`, a count, and `send`.
    let paintOf;
    class CanvasGradient {
      #paint;
      constructor(key, kind, numbers) {
        illegalKey(key);
        const list = [kind, 0, 0, 0, 0, 0, 0];
        listEach(numbers, (n, i) => { list[i + 1] = n; });
        let flat = null;
        this.#paint = {
          list,
          changes: 0,
          send(id, stroke) {
            flat ??= new Float64Array(list);
            put(id, GRADIENT);
            buffer[at++] = stroke;
            buffer[at++] = other(flat);
          },
          add(...stop) {
            flat = null;
            this.changes++;
            listAdd(list, ...each(stop));
          },
        };
      }
      static { paintOf = (v) => (typeof v === 'object' && v !== null && #paint in v ? v.#paint : undefined); }
      addColorStop(offset, color) {
        offset = Number(offset);
        if (!finite(offset)) throw new TypeError('the offset is not a finite number');
        if (offset < 0 || offset > 1) throw sizeError('the offset is not between 0 and 1');
        const c = colorOf(color);
        if (c === undefined) throw new DOMException(`'${color}' is not a color`, 'SyntaxError');
        this.#paint.add(offset, c[0], c[1], c[2], c[3]);
      }
    }
    tag(CanvasGradient);
    const gradientPaint = paintOf;
    const matrixOf = (m) => {
      const { m11 = 1, m12 = 0, m21 = 0, m22 = 1, m41 = 0, m42 = 0 } = m ??= {};
      const { a = m11, b = m12, c = m21, d = m22, e = m41, f = m42 } = m;
      return listMap([a, b, c, d, e, f], Number);
    };
    class CanvasPattern {
      #paint; #image;
      constructor(key, image, repeat) {
        illegalKey(key);
        this.#image = image;
        // What is drawn in a canvas later does not show in its pattern. That
        // of an element is copied when it gets another picture, see `leaves`.
        const own = image.element === null;
        const id = !own ? 0 : copyOf(this, image, 0, 0, image.width, image.height, image.width, image.height, false);
        this.#paint = {
          matrix: [1, 0, 0, 1, 0, 0],
          changes: 0,
          send(target, stroke) {
            put(target, PATTERN);
            buffer[at++] = stroke;
            buffer[at++] = image.element ? other(image.element) : -1;
            buffer[at++] = own ? id : image.id;
            buffer[at++] = repeat;
            for (const v of each(this.matrix)) buffer[at++] = v;
          },
        };
      }
      static {
        paintOf = (v) => gradientPaint(v) ?? (typeof v === 'object' && v !== null && #paint in v ? v.#paint : undefined);
      }
      setTransform(matrix) {
        const m = matrixOf(matrix);
        if (!finite(...each(m))) return;
        this.#paint.matrix = m;
        this.#paint.changes++;
      }
    }
    tag(CanvasPattern);

    // ----- pictures -----

    const contexts = new WeakMap(); // canvas -> what is known of its context
    let bitmapOf;
    // `{ element, id, width, height }`; null for one that is not there yet.
    const imageOf = (source) => {
      if (source instanceof Element) {
        const name = source.localName;
        if (name === 'img') {
          const size = rare(8).imageSize(source);
          return size === undefined ? null : { element: source, id: 0, width: size[0], height: size[1] };
        }
        // A film has the size that it says; its pictures may be smaller.
        if (name === 'video') {
          const size = source.readyState < 2 ? undefined : rare(8).imageSize(source);
          const { videoWidth: width, videoHeight: height } = source;
          if (size === undefined || !(width > 0 && height > 0)) return null;
          return { element: source, id: 0, width, height, kx: size[0] / width, ky: size[1] / height };
        }
        if (name === 'image') return null;
      }
      const bitmap = bitmapOf(source);
      if (bitmap !== undefined) {
        if (bitmap.id === 0) throw new DOMException('the bitmap has been closed', 'InvalidStateError');
        return bitmap;
      }
      if (source instanceof OffscreenCanvas || (source instanceof Element && source.localName === 'canvas')) {
        const { width, height } = source;
        if (width === 0 || height === 0) throw new DOMException('the canvas is empty', 'InvalidStateError');
        const c = contexts.get(source);
        if (c?.present !== undefined) {
          // What was drawn with it before comes first.
          flush();
          c.present();
        }
        return c === undefined ? null : { element: null, id: c.id, width, height };
      }
      throw new TypeError('the value is not an image');
    };
    const putImage = (target, image, sx, sy, sw, sh, dx, dy, dw, dh) => {
      put(target, IMAGE);
      buffer[at] = image.element ? other(image.element) : -1;
      buffer[at + 1] = image.id;
      at += 2;
      const { kx = 1, ky = 1 } = image;
      for (const v of each([sx * kx, sy * ky, sw * kx, sh * ky, dx, dy, dw, dh])) buffer[at++] = v;
      // The next picture of a film must not take the place of this one.
      if (image.kx !== undefined) flush();
    };
    // Makes a canvas with part of a picture in it, which lives as long as
    // `owner`. Returns its number, or 0.
    const copyOf = (owner, image, x, y, w, h, width, height, flip) => {
      const id = lent.canvasOpen(owner, null, width, height);
      if (id !== 0 && image) putImage(id, image, x, y, w, h, 0, flip ? height : 0, width, flip ? -height : height);
      return id;
    };
    // `<img>` -> the picture that its patterns share, while it is that of the
    // element.
    const patterned = new WeakMap();
    // The element is about to get another picture: what was drawn with this one
    // stays, and so does what its patterns show.
    const leaves = (element) => {
      flush();
      const image = patterned.get(element);
      if (image === undefined) return;
      patterned.delete(element);
      const { width, height } = image;
      const id = copyOf(image, image, 0, 0, width, height, width, height, false);
      flush();
      image.element = null;
      image.id = id;
    };
    class ImageBitmap {
      #image;
      constructor(key, make) {
        illegalKey(key);
        this.#image = make(this);
      }
      static {
        bitmapOf = (v) => (typeof v === 'object' && v !== null && #image in v ? v.#image : undefined);
      }
      get width() { return this.#image.width; }
      get height() { return this.#image.height; }
      close() {
        if (this.#image.id !== 0) put2(this.#image.id, RESET, 0, 0);
        this.#image = { element: null, id: 0, width: 0, height: 0 };
      }
    }
    tag(ImageBitmap);
    const { createImageBitmap } = {
      async createImageBitmap(source, ...rest) {
        const options = Object(rest.length % 4 === 1 ? listPop(rest) : undefined);
        const area = rest.length >= 4 ? listMap(listSlice(rest, 0, 4), (v) => Math.trunc(Number(v)) || 0) : null;
        if (area && (area[2] === 0 || area[3] === 0)) throw new RangeError('the area is empty');
        let image;
        // Keeps what it is made from alive until it is drawn.
        const holder = {};
        const open = (width, height) => {
          const id = lent.canvasOpen(holder, null, width, height);
          if (id === 0) throw new DOMException('there is no canvas', 'InvalidStateError');
          return { element: null, id, width, height };
        };
        if (internals.isBlob(source)) {
          image = open(0, 0);
          const size = lent.canvasDecode(image.id, internals.blobBytes(source));
          if (size === undefined) throw new DOMException('the picture cannot be decoded', 'InvalidStateError');
          [image.width, image.height] = each(size);
        } else if (source instanceof the('ImageData')) {
          image = open(source.width, source.height);
          lent.canvasWrite(image.id, source.data, source.width, 0, 0, 0, 0, source.width, source.height);
        } else {
          image = imageOf(source);
          if (image === null) {
            if (!(source instanceof OffscreenCanvas) && source.localName !== 'canvas') {
              throw new DOMException('the picture is not there', 'InvalidStateError');
            }
            image = open(source.width, source.height);
          }
        }
        let { 0: x, 1: y, 2: w, 3: h } = area ?? [0, 0, image.width, image.height];
        if (w < 0) [x, w] = each([x + w, -w]);
        if (h < 0) [y, h] = each([y + h, -h]);
        const wanted = (v) => {
          if (v === undefined) return 0;
          v = Math.trunc(Number(v));
          if (!(v > 0)) throw new DOMException('the size is not positive', 'InvalidStateError');
          return v;
        };
        let width = wanted(options.resizeWidth);
        let height = wanted(options.resizeHeight);
        if (width === 0) width = height === 0 ? w : Math.ceil(w * height / h);
        if (height === 0) height = rest.length === 0 && options.resizeWidth === undefined ? h : Math.ceil(h * width / w);
        const bitmap = new ImageBitmap(only, (owner) => {
          const id = copyOf(owner, image, x, y, w, h, width, height, options.imageOrientation === 'flipY');
          if (id === 0) throw new DOMException('there is no canvas', 'InvalidStateError');
          return { element: null, id, width, height };
        });
        flush();
        contexts.delete(holder);
        return bitmap;
      },
    };

    // ----- paths -----

    // Writes an operation of a path: into a context, or the list of a Path2D.
    const roundCorners = (radii) => {
      const list = typeof radii === 'object' && radii !== null && Symbol.iterator in radii ? [...each(radii)] : [radii];
      if (list.length < 1 || list.length > 4) throw new RangeError('there must be one to four radii');
      const all = listMap(list, (r) => {
        const pair = typeof r === 'object' && r !== null ? [Number(r.x ?? 0), Number(r.y ?? 0)] : [Number(r), Number(r)];
        if (listSome(pair, (v) => v < 0)) throw new RangeError('a radius is negative');
        return pair;
      });
      const { 0: a, 1: b = a, 2: c = a, 3: d = b } = all;
      return listFlat([a, b, c, d]);
    };
    const pathMethods = (proto, add) => define(proto, {
      moveTo(x, y) { x = +x; y = +y; add(this, MOVE_TO, x, y); },
      lineTo(x, y) { x = +x; y = +y; add(this, LINE_TO, x, y); },
      closePath() { add(this, CLOSE); },
      rect(x, y, w, h) { x = +x; y = +y; w = +w; h = +h; add(this, RECT, x, y, w, h); },
      quadraticCurveTo(a, b, x, y) { a = +a; b = +b; x = +x; y = +y; add(this, QUAD_TO, a, b, x, y); },
      bezierCurveTo(a, b, c, d, x, y) {
        a = +a; b = +b; c = +c; d = +d; x = +x; y = +y;
        add(this, CUBIC_TO, a, b, c, d, x, y);
      },
      arc(x, y, r, from, to, back = false) {
        x = +x; y = +y; r = +r; from = +from; to = +to;
        if (r < 0) throw sizeError('the radius is negative');
        add(this, ARC, x, y, r, from, to, back ? 1 : 0);
      },
      arcTo(x1, y1, x2, y2, r) {
        x1 = +x1; y1 = +y1; x2 = +x2; y2 = +y2; r = +r;
        if (r < 0) throw sizeError('the radius is negative');
        add(this, ARC_TO, x1, y1, x2, y2, r);
      },
      ellipse(x, y, rx, ry, turn, from, to, back = false) {
        x = +x; y = +y; rx = +rx; ry = +ry; turn = +turn; from = +from; to = +to;
        if (rx < 0 || ry < 0) throw sizeError('a radius is negative');
        add(this, ELLIPSE, x, y, rx, ry, turn, from, to, back ? 1 : 0);
      },
      roundRect(x, y, w, h, radii = 0) {
        x = +x; y = +y; w = +w; h = +h;
        add(this, ROUND_RECT, x, y, w, h, ...each(roundCorners(radii)));
      },
    });
    let addToPath;
    let numbersOf; // the operations of a Path2D as a Float64Array
    class Path2D {
      #parts = []; #open = []; #flat = null;
      constructor(from) {
        if (from === undefined) return;
        if (typeof from === 'object' && from !== null && #parts in from) listPush(this.#parts, numbersOf(from));
        else listPush(this.#parts, new Float64Array(lent.canvasPath(`${from}`).buffer));
      }
      static {
        addToPath = (path, ...numbers) => {
          path.#flat = null;
          listAdd(path.#open, ...each(numbers));
        };
        numbersOf = (path) => {
          if (path.#flat === null) {
            if (path.#open.length) listPush(path.#parts, new Float64Array(path.#open));
            path.#open = [];
            let flat = path.#parts[0] ?? new Float64Array(0);
            if (path.#parts.length > 1) {
              flat = new Float64Array(listReduce(path.#parts, (n, p) => n + p.length, 0));
              let start = 0;
              for (const p of each(path.#parts)) {
                flat.set(p, start);
                start += p.length;
              }
            }
            path.#parts = [flat];
            path.#flat = flat;
          }
          return path.#flat;
        };
      }
      addPath(path, transform) {
        const m = matrixOf(transform);
        const added = new Float64Array(lent.canvasPath(numbersOf(path), new Float64Array(m)).buffer);
        this.#parts = [numbersOf(this), added];
        this.#flat = null;
      }
    }
    pathMethods(Path2D.prototype, (path, ...numbers) => addToPath(path, ...each(numbers)));
    tag(Path2D);

    // ----- text -----

    const units = { px: 1, pt: 4 / 3, pc: 16, in: 96, cm: 96 / 2.54, mm: 9.6 / 2.54, q: 2.4 / 2.54, rem: 16, em: 0, ex: 0, ch: 0, '%': 0 };
    const fontPattern = /^\s*((?:(?:normal|italic|oblique|small-caps|bold|bolder|lighter|\d{1,4}|(?:(?:ultra|extra|semi)-)?(?:condensed|expanded))\s+)*)(\d+\.?\d*|\.\d+)(px|pt|pc|in|cm|mm|q|rem|em|ex|ch|%)\s*(?:\/\s*[\w.%]+\s*)?(["'\s].*)$/i;
    const widths = new Map(each([['ultra-condensed', 0.5], ['extra-condensed', 0.625], ['condensed', 0.75], ['semi-condensed', 0.875], ['normal', 1],
      ['semi-expanded', 1.125], ['expanded', 1.25], ['extra-expanded', 1.5], ['ultra-expanded', 2]]));
    const parseFont = (text, element) => {
      const m = text.length < 2000 ? fontPattern.exec(text) : null;
      if (m === null || /[;{}!]|,\s*$/.test(m[4])) return null;
      const families = listMap(splitCss(m[4], ','), (name) => name.trim());
      if (listSome(families, (name) => name === '')) return null;
      const font = { size: Number(m[2]), weight: 400, italic: false, smallCaps: false, stretch: 'normal', families: families.join(', ') };
      const unit = m[3].toLowerCase();
      const relative = () => (element && parseFloat(native.computed(element, 'font-size'))) || 10;
      font.size *= units[unit] || relative() * (unit === '%' ? 0.01 : unit === 'em' ? 1 : 0.5);
      for (const word of each(m[1].toLowerCase().split(/\s+/))) {
        if (word === 'italic' || word === 'oblique') font.italic = true;
        else if (word === 'small-caps') font.smallCaps = true;
        else if (word === 'bold' || word === 'bolder') font.weight = 700;
        else if (word === 'lighter') font.weight = 100;
        else if (/^\d/.test(word)) font.weight = Number(word);
        else if (widths.has(word) && word !== 'normal') font.stretch = word;
      }
      if (font.weight < 1 || font.weight > 1000) return null;
      font.text = `${font.italic ? 'italic ' : ''}${font.smallCaps ? 'small-caps ' : ''}`
        + `${font.weight === 400 ? '' : font.weight === 700 ? 'bold ' : `${font.weight} `}${font.stretch === 'normal' ? '' : `${font.stretch} `}${font.size}px ${font.families}`;
      return font;
    };
    const parseSpacing = (text, size) => {
      const m = /^\s*([+-]?(?:\d+\.?\d*|\.\d+))(px|pt|pc|in|cm|mm|q|rem|em|ex|ch)\s*$/i.exec(text);
      if (m === null) return null;
      const unit = m[2].toLowerCase();
      return Number(m[1]) * (units[unit] || size * (unit === 'em' ? 1 : 0.5));
    };
    class TextMetrics {
      constructor(key = undefined, { 0: width, 1: left, 2: right, 3: up, 4: down, 5: ascent, 6: descent } = {}, align, baseline) {
        illegalKey(key);
        // From the left end of the alphabetic baseline to what is in use.
        const above = [0, ascent, ascent * 0.8, (ascent - descent) / 2, -descent, -descent][baseline];
        const along = [0, width, 0, width, width / 2][align];
        saveRecord(this, 'TextMetrics', {
          width, actualBoundingBoxLeft: left + along, actualBoundingBoxRight: right - along,
          fontBoundingBoxAscent: ascent - above, fontBoundingBoxDescent: descent + above,
          actualBoundingBoxAscent: up - above, actualBoundingBoxDescent: down + above,
          emHeightAscent: ascent - above, emHeightDescent: descent + above,
          hangingBaseline: ascent * 0.8 - above, alphabeticBaseline: -above, ideographicBaseline: -descent - above,
        });
      }
    }
    recordFields(TextMetrics, 'width actualBoundingBoxLeft actualBoundingBoxRight fontBoundingBoxAscent '
      + 'fontBoundingBoxDescent actualBoundingBoxAscent actualBoundingBoxDescent emHeightAscent emHeightDescent '
      + 'hangingBaseline alphabeticBaseline ideographicBaseline');
    tag(TextMetrics);
    const aligns = ['start', 'end', 'left', 'right', 'center'];
    const baselines = ['alphabetic', 'top', 'hanging', 'middle', 'ideographic', 'bottom'];

    // ----- contexts -----

    const composites = ('source-over source-in source-out source-atop destination-over destination-in destination-out '
      + 'destination-atop lighter copy xor multiply screen overlay darken lighten color-dodge color-burn hard-light '
      + 'soft-light difference exclusion hue saturation color luminosity').split(' ');
    const variants = ['normal', 'small-caps', 'all-small-caps', 'petite-caps', 'all-petite-caps', 'unicase', 'titling-caps'];
    const caps = ['butt', 'round', 'square'];
    const joins = ['miter', 'round', 'bevel'];
    const qualities = ['low', 'medium', 'high'];
    // Parts of the state that are sent when something is drawn.
    const { 0: MOVED, 1: LINED, 2: SHADED, 3: LETTERED, 4: FILLED, 5: STROKED } = [1, 2, 4, 8, 16, 32];
    const none = new Float64Array(0);
    const newState = () => ({
      a: 1, b: 0, c: 0, d: 1, e: 0, f: 0,
      fill: '#000000', fillPaint: null, fillColor: null, fillChanges: 0,
      stroke: '#000000', strokePaint: null, strokeColor: null, strokeChanges: 0,
      alpha: 1, composite: 0,
      shadow: [0, 0, 0, 0, 'rgba(0, 0, 0, 0)'], blur: 0, shadowX: 0, shadowY: 0,
      width: 1, cap: 0, join: 0, miter: 10, dash: none, dashOffset: 0,
      smooth: true, quality: 0, filter: 'none',
      font: { size: 10, weight: 400, italic: false, smallCaps: false, families: 'sans-serif', text: '10px sans-serif' },
      letterSpacing: '0px', wordSpacing: '0px', align: 0, baseline: 0, direction: 'inherit',
      kerning: 'auto', stretch: 'normal', caps: 'normal', rendering: 'auto',
    });
    const MAX_SAVED = 10_000;
    const fontNumbers = (c) => {
      const { font, letterSpacing, wordSpacing, align, baseline, direction } = c.s;
      const rtl = direction === 'rtl'
        || (direction === 'inherit' && c.element !== null && native.computed(c.element, 'direction') === 'rtl');
      return [0, font.size, font.weight, font.italic ? 1 : 0, listIndexOf(variants, c.s.caps),
        parseSpacing(letterSpacing, font.size), parseSpacing(wordSpacing, font.size), align, baseline, rtl ? 1 : 0, widths.get(c.s.stretch),
        +(c.s.kerning === 'normal' || (c.s.kerning === 'auto' && c.s.rendering !== 'optimizeSpeed')),
        +(c.s.rendering !== 'optimizeSpeed')];
    };
    const move = (c) => {
      const s = c.s;
      c.dirty &= ~MOVED;
      put6(c.id, TRANSFORM, s.a, s.b, s.c, s.d, s.e, s.f);
    };
    const putPaint = (c, stroke, paint, color) => {
      if (paint !== null) paint.send(c.id, stroke);
      else {
        put(c.id, COLOR);
        buffer[at] = stroke;
        for (let i = 0; i < 4; i++) buffer[at + 1 + i] = color[i];
        at += 5;
      }
    };
    const sync = (c) => {
      const s = c.s;
      const dirty = c.dirty;
      c.dirty = 0;
      room();
      if (dirty & MOVED) move(c);
      if (dirty & FILLED) putPaint(c, 0, s.fillPaint, s.fillColor);
      if (dirty & STROKED) putPaint(c, 1, s.strokePaint, s.strokeColor);
      if (dirty & LINED) put6(c.id, LINE, s.width, s.cap, s.join, s.miter, s.dash.length ? other(s.dash) : -1, s.dashOffset);
      if (dirty & SHADED) {
        put4(c.id, SHADOW, s.shadow[0], s.shadow[1], s.shadow[2], s.shadow[3]);
        buffer[at] = s.blur;
        buffer[at + 1] = s.shadowX;
        buffer[at + 2] = s.shadowY;
        at += 3;
      }
      if (dirty & LETTERED) {
        const numbers = fontNumbers(c);
        numbers[0] = other(s.font.families);
        putAll(c.id, FONT, numbers);
      }
    };
    // Before something is drawn with the fill or stroke paint.
    const ready = (c) => {
      if (c.dirty !== 0) sync(c);
    };
    const readyFill = (c) => {
      const s = c.s;
      if (s.fillPaint !== null && s.fillPaint.changes !== s.fillChanges) {
        s.fillChanges = s.fillPaint.changes;
        c.dirty |= FILLED;
      }
      if (c.dirty !== 0) sync(c);
    };
    const readyStroke = (c) => {
      const s = c.s;
      if (s.strokePaint !== null && s.strokePaint.changes !== s.strokeChanges) {
        s.strokeChanges = s.strokePaint.changes;
        c.dirty |= STROKED;
      }
      if (c.dirty !== 0) sync(c);
    };
    const reset = (c) => {
      flush();
      const { 0: width, 1: height } = lent.canvasFits(c.id, c.canvas.width, c.canvas.height);
      c.s = newState();
      c.stack = [];
      c.dirty = 0;
      put2(c.id, RESET, width, height);
      flush();
    };
    const rule = (name) => {
      if (name === undefined || name === 'nonzero') return 0;
      if (name === 'evenodd') return 1;
      throw new TypeError(`'${name}' is not a fill rule`);
    };
    // `(path?, rule?)`
    const putPath = (c, code, args) => {
      const path = args[0] instanceof Path2D ? args[0] : null;
      const how = code === STROKE ? 0 : rule(args[path ? 1 : 0]);
      put(c.id, code);
      buffer[at] = how;
      buffer[at + 1] = path ? other(numbersOf(path)) : -1;
      at += 2;
    };
    const drawText = (c, text, x, y, max, stroke) => {
      text = `${text}`;
      x = +x;
      y = +y;
      if (max !== undefined && !((max = +max) > 0)) return;
      if (/[\t\n\v\f\r]/.test(text)) text = text.replace(/[\t\n\v\f\r]/g, ' ');
      if (stroke) readyStroke(c);
      else readyFill(c);
      put(c.id, TEXT);
      buffer[at] = other(text);
      buffer[at + 1] = x;
      buffer[at + 2] = y;
      buffer[at + 3] = max ?? NaN;
      buffer[at + 4] = stroke;
      at += 5;
    };
    let of; // context -> what is known of it
    const setPaint = (c, value, stroke) => {
      const s = c.s;
      const paint = paintOf(value);
      let color = null;
      if (paint === undefined) {
        value = `${value}`;
        if (value === (stroke ? s.stroke : s.fill)) return;
        color = colorOf(value, c.element);
        if (color === undefined || color[4] === (stroke ? s.stroke : s.fill)) return;
        value = color[4];
      }
      if (stroke) {
        s.stroke = value;
        s.strokePaint = paint ?? null;
        s.strokeColor = color;
        s.strokeChanges = paint?.changes ?? 0;
        c.dirty |= STROKED;
      } else {
        s.fill = value;
        s.fillPaint = paint ?? null;
        s.fillColor = color;
        s.fillChanges = paint?.changes ?? 0;
        c.dirty |= FILLED;
      }
    };
    const setNumber = (c, name, value, part, ok) => {
      value = Number(value);
      if (!Number.isFinite(value) || !ok(value) || c.s[name] === value) return;
      c.s[name] = value;
      c.dirty |= part;
    };
    const setWord = (c, name, value, list, part) => {
      const i = list.indexOf(`${value}`);
      if (i < 0 || c.s[name] === i) return;
      c.s[name] = i;
      c.dirty |= part;
    };
    const positive = (v) => v > 0;
    const any = () => true;
    const multiply = (ctx, a, b, c, d, e, f) => {
      if (!finite(a, b, c, d, e, f)) return;
      const k = of(ctx);
      const s = k.s;
      const { a: sa, b: sb, c: sc, d: sd } = s;
      s.a = sa * a + sc * b;
      s.b = sb * a + sd * b;
      s.c = sa * c + sc * d;
      s.d = sb * c + sd * d;
      s.e += sa * e + sc * f;
      s.f += sb * e + sd * f;
      k.dirty |= MOVED;
    };
    class CanvasRenderingContext2D {
      #c;
      constructor(key, canvas, options) {
        guardHeir(key);
        const element = key === only && canvas instanceof Element ? canvas : null;
        const id = lent.canvasOpen(this, element, canvas.width, canvas.height);
        this.#c = { id, canvas, element, s: newState(), stack: [], dirty: 0, options };
      }
      static { of = (context) => context.#c; }
      get canvas() { return this.#c.canvas; }
      getContextAttributes() {
        const { alpha = true, desynchronized = false, colorSpace = 'srgb', willReadFrequently = false } = Object(this.#c.options);
        return { alpha: !!alpha, desynchronized: !!desynchronized, colorSpace, willReadFrequently: !!willReadFrequently };
      }
      isContextLost() { return false; }

      save() {
        const c = this.#c;
        if (c.stack.length >= MAX_SAVED) throw new DOMException('too many saved states', 'QuotaExceededError');
        ready(c);
        put(c.id, SAVE);
        listPush(c.stack, c.s);
        c.s = { ...c.s };
      }
      restore() {
        const c = this.#c;
        if (c.stack.length === 0) return;
        c.dirty = 0;
        put(c.id, RESTORE);
        c.s = listPop(c.stack);
      }
      reset() { reset(this.#c); }

      scale(x, y) { x = +x; y = +y; multiply(this, x, 0, 0, y, 0, 0); }
      rotate(angle) {
        angle = +angle;
        const { 0: sin, 1: cos } = [Math.sin(angle), Math.cos(angle)];
        multiply(this, cos, sin, -sin, cos, 0, 0);
      }
      translate(x, y) { x = +x; y = +y; multiply(this, 1, 0, 0, 1, x, y); }
      transform(a, b, c, d, e, f) { multiply(this, +a, +b, +c, +d, +e, +f); }
      setTransform(...m) {
        m = m.length < 2 ? matrixOf(m[0]) : listMap(m, Number);
        if (m.length < 6) throw new TypeError('6 arguments required');
        if (!finite(...each(m))) return;
        [this.#c.s.a, this.#c.s.b, this.#c.s.c, this.#c.s.d, this.#c.s.e, this.#c.s.f] = each(m);
        this.#c.dirty |= MOVED;
      }
      resetTransform() { this.setTransform(1, 0, 0, 1, 0, 0); }
      getTransform() {
        const { a, b, c, d, e, f } = this.#c.s;
        return new (the('DOMMatrix'))(each([a, b, c, d, e, f]));
      }

      get fillStyle() { return this.#c.s.fill; }
      set fillStyle(v) { setPaint(this.#c, v, false); }
      get strokeStyle() { return this.#c.s.stroke; }
      set strokeStyle(v) { setPaint(this.#c, v, true); }
      createLinearGradient(...n) { return makeGradient(0, n, 4); }
      createRadialGradient(...n) { return makeGradient(1, n, 6); }
      createConicGradient(...n) { return makeGradient(2, n, 3); }
      createPattern(image, repetition) {
        const repeat = { __proto__: null, '': 3, repeat: 3, 'repeat-x': 1, 'repeat-y': 2, 'no-repeat': 0 }[
          repetition === null ? '' : `${repetition}`];
        if (repeat === undefined) throw new DOMException(`'${repetition}' is not a repetition`, 'SyntaxError');
        let source = imageOf(image);
        if (source === null) return null;
        if (source.element) {
          const known = patterned.get(source.element);
          if (known === undefined) patterned.set(source.element, source);
          else source = known;
        }
        return new CanvasPattern(only, source, repeat);
      }
      get globalAlpha() { return this.#c.s.alpha; }
      set globalAlpha(v) {
        v = Number(v);
        const c = this.#c;
        if (!(v >= 0 && v <= 1) || v === c.s.alpha) return;
        c.s.alpha = v;
        put(c.id, ALPHA);
        buffer[at++] = v;
      }
      get globalCompositeOperation() { return composites[this.#c.s.composite]; }
      set globalCompositeOperation(v) {
        const c = this.#c;
        const i = composites.indexOf(`${v}`);
        if (i < 0 || i === c.s.composite) return;
        c.s.composite = i;
        put(c.id, COMPOSITE);
        buffer[at++] = i;
      }
      get filter() { return this.#c.s.filter; }
      set filter(v) {
        const c = this.#c;
        v = `${v}`.trim();
        if (v === c.s.filter || !/^(none|([a-z-]+\([^()]*(\([^()]*\)[^()]*)*\)\s*)+)$/i.test(v) || v.length > 2000) return;
        c.s.filter = v;
        put(c.id, FILTER);
        buffer[at++] = other(v === 'none' ? '' : v);
      }
      get shadowColor() { return this.#c.s.shadow[4]; }
      set shadowColor(v) {
        const c = this.#c;
        const color = colorOf(v, c.element);
        if (color === undefined) return;
        c.s.shadow = color;
        c.dirty |= SHADED;
      }
      get shadowBlur() { return this.#c.s.blur; }
      set shadowBlur(v) { setNumber(this.#c, 'blur', v, SHADED, (n) => n >= 0); }
      get shadowOffsetX() { return this.#c.s.shadowX; }
      set shadowOffsetX(v) { setNumber(this.#c, 'shadowX', v, SHADED, any); }
      get shadowOffsetY() { return this.#c.s.shadowY; }
      set shadowOffsetY(v) { setNumber(this.#c, 'shadowY', v, SHADED, any); }
      get lineWidth() { return this.#c.s.width; }
      set lineWidth(v) { setNumber(this.#c, 'width', v, LINED, positive); }
      get lineCap() { return caps[this.#c.s.cap]; }
      set lineCap(v) { setWord(this.#c, 'cap', v, caps, LINED); }
      get lineJoin() { return joins[this.#c.s.join]; }
      set lineJoin(v) { setWord(this.#c, 'join', v, joins, LINED); }
      get miterLimit() { return this.#c.s.miter; }
      set miterLimit(v) { setNumber(this.#c, 'miter', v, LINED, positive); }
      get lineDashOffset() { return this.#c.s.dashOffset; }
      set lineDashOffset(v) { setNumber(this.#c, 'dashOffset', v, LINED, any); }
      setLineDash(list) {
        const dash = Array.from(list, Number);
        if (!listEvery(dash, (v) => v >= 0 && v < Infinity)) return;
        this.#c.s.dash = new Float64Array(dash.length % 2 ? [...each(dash), ...each(dash)] : dash);
        this.#c.dirty |= LINED;
      }
      getLineDash() { return [...each(this.#c.s.dash)]; }
      get imageSmoothingEnabled() { return this.#c.s.smooth; }
      set imageSmoothingEnabled(v) {
        this.#c.s.smooth = !!v;
        put2(this.#c.id, SMOOTHING, v ? 1 : 0, this.#c.s.quality);
      }
      get imageSmoothingQuality() { return qualities[this.#c.s.quality]; }
      set imageSmoothingQuality(v) {
        const c = this.#c;
        const i = qualities.indexOf(`${v}`);
        if (i < 0) return;
        c.s.quality = i;
        put2(c.id, SMOOTHING, c.s.smooth ? 1 : 0, i);
      }

      get font() { return this.#c.s.font.text; }
      set font(v) {
        const c = this.#c;
        v = `${v}`;
        if (v === c.s.font.text && c.s.stretch === c.s.font.stretch
          && c.s.caps === (c.s.font.smallCaps ? 'small-caps' : 'normal')) return;
        const font = parseFont(v, c.element);
        if (font === null) return;
        c.s.font = font;
        c.s.caps = font.smallCaps ? 'small-caps' : 'normal';
        c.s.stretch = font.stretch;
        c.dirty |= LETTERED;
      }
      get textAlign() { return aligns[this.#c.s.align]; }
      set textAlign(v) { setWord(this.#c, 'align', v, aligns, LETTERED); }
      get textBaseline() { return baselines[this.#c.s.baseline]; }
      set textBaseline(v) { setWord(this.#c, 'baseline', v, baselines, LETTERED); }
      get direction() { return this.#c.s.direction; }
      set direction(v) {
        if (!/^(ltr|rtl|inherit)$/.test(v)) return;
        this.#c.s.direction = `${v}`;
        this.#c.dirty |= LETTERED;
      }
      get letterSpacing() { return this.#c.s.letterSpacing; }
      set letterSpacing(v) {
        if (parseSpacing(`${v}`, 1) === null) return;
        this.#c.s.letterSpacing = `${v}`;
        this.#c.dirty |= LETTERED;
      }
      get wordSpacing() { return this.#c.s.wordSpacing; }
      set wordSpacing(v) {
        if (parseSpacing(`${v}`, 1) === null) return;
        this.#c.s.wordSpacing = `${v}`;
        this.#c.dirty |= LETTERED;
      }
      get fontKerning() { return this.#c.s.kerning; }
      set fontKerning(v) {
        v = `${v}`;
        if (!/^(auto|normal|none)$/.test(v)) return;
        this.#c.s.kerning = v;
        this.#c.dirty |= LETTERED;
      }
      get fontStretch() { return this.#c.s.stretch; }
      set fontStretch(v) {
        if (!widths.has(`${v}`)) return;
        this.#c.s.stretch = `${v}`;
        this.#c.dirty |= LETTERED;
      }
      get fontVariantCaps() { return this.#c.s.caps; }
      set fontVariantCaps(v) {
        v = `${v}`;
        if (listIndexOf(variants, v) < 0) return;
        this.#c.s.caps = v;
        this.#c.dirty |= LETTERED;
      }
      get textRendering() { return this.#c.s.rendering; }
      set textRendering(v) {
        v = `${v}`;
        if (!/^(auto|optimizeSpeed|optimizeLegibility|geometricPrecision)$/.test(v)) return;
        this.#c.s.rendering = v;
        this.#c.dirty |= LETTERED;
      }
      fillText(text, x, y, max) { drawText(this.#c, text, x, y, max, 0); }
      strokeText(text, x, y, max) { drawText(this.#c, text, x, y, max, 1); }
      measureText(text) {
        const c = this.#c;
        text = `${text}`.replace(/[\t\n\v\f\r]/g, ' ');
        const font = fontNumbers(c);
        const numbers = lent.canvasText(text, new Float64Array(font), c.s.font.families);
        const { align, baseline } = c.s;
        // Start and end change places from right to left.
        return new TextMetrics(only, numbers ?? [0, 0, 0, 0, 0, 0, 0], align < 2 && font[9] ? 1 - align : align, baseline);
      }

      fillRect(x, y, w, h) {
        x = +x; y = +y; w = +w; h = +h;
        readyFill(this.#c);
        put4(this.#c.id, FILL_RECT, x, y, w, h);
      }
      strokeRect(x, y, w, h) {
        x = +x; y = +y; w = +w; h = +h;
        readyStroke(this.#c);
        put4(this.#c.id, STROKE_RECT, x, y, w, h);
      }
      clearRect(x, y, w, h) {
        x = +x; y = +y; w = +w; h = +h;
        ready(this.#c);
        put4(this.#c.id, CLEAR_RECT, x, y, w, h);
      }
      beginPath() { put(this.#c.id, BEGIN); }
      fill(...args) { readyFill(this.#c); putPath(this.#c, FILL, args); }
      stroke(...args) { readyStroke(this.#c); putPath(this.#c, STROKE, args); }
      clip(...args) { ready(this.#c); putPath(this.#c, CLIP, args); }
      #hit(args, stroke) {
        const path = args[0] instanceof Path2D ? listShift(args) : null;
        const { 0: x, 1: y } = listMap(args, Number);
        const how = stroke ? 0 : rule(args[2]);
        const c = this.#c;
        if (c.dirty & MOVED) move(c);
        flush();
        return lent.canvasHit(c.id, x, y, how, stroke ? c.s.width : 0, path ? numbersOf(path) : undefined);
      }
      isPointInPath(...args) { return this.#hit(args, false); }
      isPointInStroke(...args) { return this.#hit(args, true); }
      drawFocusIfNeeded() {}

      drawImage(source, ...n) {
        if (n.length !== 2 && n.length !== 4 && n.length !== 8) throw new TypeError('3, 5 or 9 arguments required');
        n = listMap(n, Number);
        const image = imageOf(source);
        if (image === null || !finite(...each(n))) return;
        let { 0: sx, 1: sy, 2: sw, 3: sh, 4: dx, 5: dy, 6: dw, 7: dh } = n;
        if (n.length < 8) [sx, sy, sw, sh, dx, dy, dw = image.width, dh = image.height] = each([0, 0, image.width, image.height, ...each(n)]);
        if (sw < 0) [sx, sw] = each([sx + sw, -sw]);
        if (sh < 0) [sy, sh] = each([sy + sh, -sh]);
        if (sw === 0 || sh === 0 || dw === 0 || dh === 0) return;
        ready(this.#c);
        putImage(this.#c.id, image, sx, sy, sw, sh, dx, dy, dw, dh);
      }
      createImageData(a, b) {
        const { ImageData } = { ImageData: the('ImageData') };
        if (typeof a === 'object') return new ImageData(a.width, a.height);
        const { 0: w, 1: h } = listMap([Math.trunc(a), Math.trunc(b)], Math.abs);
        if (!finite(w, h)) throw new TypeError('a size is not a finite number');
        if (w === 0 || h === 0) throw sizeError('a size is 0');
        return new ImageData(w, h);
      }
      getImageData(...n) {
        let { 0: x, 1: y, 2: w, 3: h } = listMap(listSlice(n, 0, 4), Math.trunc);
        if (n.length < 4 || !finite(x, y, w, h)) throw new TypeError('4 finite numbers are required');
        if (w === 0 || h === 0) throw sizeError('a size is 0');
        if (w < 0) [x, w] = each([x + w, -w]);
        if (h < 0) [y, h] = each([y + h, -h]);
        const { id } = this.#c;
        flush();
        // Throws if they are not for script, as `canvasEncode` does.
        const bytes = lent.canvasRead(id, x, y, w, h);
        if (bytes === undefined) throw new RangeError('the area is too large');
        return new (the('ImageData'))(new Uint8ClampedArray(bytes.buffer), w, h);
      }
      putImageData(image, x, y, left = 0, top = 0, width = image?.width, height = image?.height) {
        if (!(image instanceof the('ImageData'))) throw new TypeError("parameter 1 is not of type 'ImageData'");
        [x, y, left, top, width, height] = each(listMap([x, y, left, top, width, height], (v) => Math.trunc(Number(v))));
        if (!finite(x, y, left, top, width, height)) throw new TypeError('a number is not finite');
        if (width < 0) [left, width] = each([left + width, -width]);
        if (height < 0) [top, height] = each([top + height, -height]);
        if (left < 0) [left, width] = each([0, width + left]);
        if (top < 0) [top, height] = each([0, height + top]);
        width = Math.min(width, image.width - left);
        height = Math.min(height, image.height - top);
        flush();
        lent.canvasWrite(this.#c.id, image.data, image.width, x, y, left, top, width, height);
      }
    }
    const makeGradient = (kind, numbers, count) => {
      numbers = listMap(listSlice(numbers, 0, count), Number);
      if (numbers.length < count || !finite(...each(numbers))) throw new TypeError(`${count} finite numbers are required`);
      if (kind === 1 && (numbers[2] < 0 || numbers[5] < 0)) throw sizeError('a radius is negative');
      return new CanvasGradient(only, kind, numbers);
    };
    // Few arguments are common, and arrays for them are not free.
    pathMethods(CanvasRenderingContext2D.prototype, (context, code, a, b, x, y, ...rest) => {
      const c = of(context);
      if (c.dirty & MOVED) move(c);
      if (a === undefined) put(c.id, code);
      else if (x === undefined) put2(c.id, code, a, b);
      else {
        put4(c.id, code, a, b, x, y);
        for (let i = 0; i < rest.length; i++) buffer[at++] = rest[i];
      }
    });
    tag(CanvasRenderingContext2D);
    class OffscreenCanvasRenderingContext2D extends CanvasRenderingContext2D {
      constructor(key = undefined, canvas = undefined, options = undefined) {
        guard(key);
        super(heir, canvas, options);
      }
    }
    tag(OffscreenCanvasRenderingContext2D);

    // ----- canvases -----

    // Empties a canvas and gives it this size, or what there is room for.
    const fit = (c, width, height) => {
      flush();
      const size = lent.canvasFits(c.id, width, height);
      put2(c.id, RESET, size[0], size[1]);
      flush();
      c.is = [width, height];
      return size;
    };
    // The same, but boxes are not laid out anew if it has that size.
    const empty = (c, width, height) => {
      if (c.is === undefined || c.is[0] !== width || c.is[1] !== height) fit(c, width, height);
      else put4(c.id, CLEAR_RECT, 0, 0, width, height);
    };
    // Shows pictures that were made elsewhere.
    class ImageBitmapRenderingContext {
      #c;
      constructor(key, canvas) {
        illegalKey(key);
        const id = lent.canvasOpen(this, canvas instanceof Element ? canvas : null, canvas.width, canvas.height);
        this.#c = { id, canvas, context: this, shows: true };
        if (id !== 0) contexts.set(canvas, this.#c);
      }
      get canvas() { return this.#c.canvas; }
      transferFromImageBitmap(bitmap) {
        const c = this.#c;
        if (bitmap === null || bitmap === undefined) return void fit(c, c.canvas.width, c.canvas.height);
        const image = bitmapOf(bitmap);
        if (image === undefined) throw new TypeError("parameter 1 is not of type 'ImageBitmap'");
        if (image.id === 0) throw new DOMException('the bitmap has been closed', 'InvalidStateError');
        const { width, height } = image;
        empty(c, width, height);
        putImage(c.id, image, 0, 0, width, height, 0, 0, width, height);
        apply(close, bitmap, []);
      }
    }
    tag(ImageBitmapRenderingContext);
    const { close } = ImageBitmap.prototype;
    const awayError = () => new DOMException('the canvas was handed to script elsewhere', 'InvalidStateError');
    const contextOf = (canvas, type, options, Context) => {
      type = `${type}`;
      const wantsGL = drawsWebGL && (type === 'webgl' || type === 'webgl2' || type === 'experimental-webgl');
      const shows = type === 'bitmaprenderer';
      if (type !== '2d' && !wantsGL && !shows) return null;
      const known = contexts.get(canvas);
      if (known?.away) throw awayError();
      if (known !== undefined && (shows || known.shows)) return shows && known.shows ? known.context : null;
      // `present` is there with WebGL. A canvas has one kind of context.
      if (known !== undefined) return wantsGL === (known.present !== undefined) && known.two === (wantsGL ? type === 'webgl2' : undefined) ? known.context : null;
      if (wantsGL) {
        const made = webgl().open(canvas, options, type === 'webgl2');
        if (made === null) return null;
        contexts.set(canvas, made);
        return made.context;
      }
      if (shows) {
        const context = new ImageBitmapRenderingContext(only, canvas);
        return contexts.has(canvas) ? context : null;
      }
      const context = new Context(only, canvas, options);
      const c = of(context);
      if (c.id === 0) return null;
      c.context = context;
      contexts.set(canvas, c);
      return context;
    };
    // The file of a canvas: `[type, bytes]`, or undefined if it is empty.
    const encoded = (canvas, type, quality) => {
      type = `${type ?? 'image/png'}`.toLowerCase();
      flush();
      const known = contexts.get(canvas);
      known?.present?.();
      let id = known?.id;
      const owner = {};
      id ??= lent.canvasOpen(owner, null, canvas.width, canvas.height);
      return lent.canvasEncode(id, type, quality);
    };
    const blobOf = (file) => (file === undefined ? null : new (the('Blob'))(only, { bytes: file[1], type: file[0] }));
    // Canvases without an element whose pictures an element shows. Script may have them in a worker, with a pipe between, see
    // prelude_work.js: a frame goes there as [width, height, pixels], and an answer comes when it was shown. The next
    // waits for that, so a page that is not seen has nobody draw.
    const links = new WeakMap(), activeLinks = new Set(), elements = new Map();
    const unlink = (link) => {
      if (!link || !activeLinks.delete(link)) return;
      const canvas = link.canvas.deref();
      if (canvas !== undefined) links.delete(canvas);
      work().closePipe(link.pipe);
      if (link.busy) onFree?.();
    };
    let isOffscreen, partsOf, leave;
    let onFree = null;
    const sendFrame = (canvas, link) => {
      const c = contexts.get(canvas);
      if (c === undefined) return;
      const { pipe } = link;
      const { width, height } = canvas;
      if (pipe.id === 0) {
        if (pipe.other === null || !pipe.other.show(c.id, width, height, null)) unlink(link);
        return;
      }
      if (link.busy) {
        link.late = true;
        return;
      }
      const data = lent.canvasRead(c.id, 0, 0, width, height) ?? null;
      link.busy = true;
      work().send(pipe, [width, height, data], data === null ? [] : [data.buffer]);
    };
    const linkTo = (canvas, pipe) => {
      const link = { pipe, canvas: new PrivateRef(canvas), busy: false, late: false };
      activeLinks.add(link);
      links.set(canvas, link);
      pipe.hear = (message) => {
        link.busy = false;
        const canvas = link.canvas.deref();
        if (message === null || canvas === undefined) unlink(link);
        else if (link.late) {
          link.late = false;
          sendFrame(canvas, link);
        }
        onFree?.();
      };
      work().startPipe(pipe);
      return canvas;
    };
    const handOver = (element) => {
      if (contexts.has(element)) throw new DOMException('the canvas has a context already', 'InvalidStateError');
      const { width, height } = element;
      new ImageBitmapRenderingContext(only, element);
      const c = contexts.get(element);
      if (c === undefined) throw new DOMException('there is no canvas', 'InvalidStateError');
      c.away = true;
      const { 0: near, 1: far } = work().twoPipes();
      // The pipe must not keep the element.
      const weak = new PrivateRef(element);
      elements.set(near, weak);
      near.show = (id, w, h, data) => {
        const shown = weak.deref();
        if (shown === undefined) {
          elements.delete(near);
          work().closePipe(near);
          return false;
        }
        const own = contexts.get(shown);
        if (ownAttr(shown, 'width') !== `${w}`) putAttr(shown, 'width', `${w}`);
        if (ownAttr(shown, 'height') !== `${h}`) putAttr(shown, 'height', `${h}`);
        empty(own, w, h);
        if (id !== 0) putImage(own.id, { element: null, id }, 0, 0, w, h, 0, 0, w, h);
        flush();
        if (data !== null) lent.canvasWrite(own.id, data, w, 0, 0, 0, 0, w, h);
        return true;
      };
      near.hear = (message) => {
        if (message === null) {
          elements.delete(near);
          return work().closePipe(near);
        }
        if (!near.show(0, ...each(message.data))) return;
        nextFrame(() => work().send(near, 0, []));
      };
      work().startPipe(near);
      return linkTo(new OffscreenCanvas(width, height), far);
    };
    const bitmapFrom = (width, height, data) => new ImageBitmap(only, (owner) => {
      const id = lent.canvasOpen(owner, null, width, height);
      if (id === 0) throw new DOMException('there is no canvas', 'InvalidStateError');
      if (data !== null) lent.canvasWrite(id, data, width, 0, 0, 0, 0, width, height);
      return { element: null, id, width, height };
    });
    class OffscreenCanvas extends EventTarget {
      #width; #height; #gone = false;
      constructor(width, height) {
        super();
        [this.#width, this.#height] = each(listMap([width, height], (v) => {
          v = Math.trunc(Number(v));
          if (!(v >= 0 && v <= Number.MAX_SAFE_INTEGER)) throw new TypeError('a size is out of range');
          return v;
        }));
      }
      get width() { return this.#width; }
      set width(v) { this.#width = Math.max(0, Math.trunc(Number(v)) || 0); resized(this); }
      get height() { return this.#height; }
      set height(v) { this.#height = Math.max(0, Math.trunc(Number(v)) || 0); resized(this); }
      static {
        isOffscreen = (v) => typeof v === 'object' && v !== null && #gone in v;
        // Its size and the pipe to its element, for the one that takes its place.
        partsOf = (canvas) => {
          if (canvas.#gone) throw new DOMException('an OffscreenCanvas has been transferred already', 'DataCloneError');
          if (contexts.has(canvas)) throw new DOMException('an OffscreenCanvas with a context cannot be transferred', 'InvalidStateError');
          return [canvas.#width, canvas.#height, links.get(canvas)?.pipe ?? null];
        };
        leave = (canvas) => {
          activeLinks.delete(links.get(canvas));
          links.delete(canvas);
          canvas.#gone = true;
          canvas.#width = canvas.#height = 0;
        };
      }
      getContext(type, options) {
        if (this.#gone) throw awayError();
        return contextOf(this, type, options, OffscreenCanvasRenderingContext2D);
      }
      async convertToBlob(options) {
        const blob = blobOf(encoded(this, options?.type, options?.quality));
        if (blob === null) throw sizeError('the canvas is empty');
        return blob;
      }
      transferToImageBitmap() {
        const c = contexts.get(this);
        if (c === undefined) throw new DOMException('the canvas has no context', 'InvalidStateError');
        const { width, height } = this;
        flush();
        c.present?.();
        const bitmap = new ImageBitmap(only, (owner) => ({
          element: null, id: copyOf(owner, { element: null, id: c.id }, 0, 0, width, height, width, height, false), width, height,
        }));
        if (c.present !== undefined || c.shows) {
          fit(c, width, height);
          c.leave?.();
          return bitmap;
        }
        // The state stays; only the pixels go.
        ready(c);
        put(c.id, SAVE);
        put6(c.id, TRANSFORM, 1, 0, 0, 1, 0, 0);
        put4(c.id, CLEAR_RECT, 0, 0, width, height);
        put(c.id, RESTORE);
        return bitmap;
      }
    }
    tag(OffscreenCanvas);
    const resized = (canvas) => {
      const c = contexts.get(canvas);
      if (c === undefined) return;
      if (c.away) return;
      if (c.present === undefined && !c.shows) return reset(c);
      const { 0: width, 1: height } = fit(c, canvas.width, canvas.height);
      c.resized?.(width, height);
    };
    // The pixels of a picture as RGBA, for textures; null if it is not there yet.
    const pixelsOf = (source) => {
      const image = imageOf(source);
      if (image === null) {
        // A canvas that nobody has drawn on is empty.
        if (!(source instanceof OffscreenCanvas) && source.localName !== 'canvas') return null;
        const { width, height } = source;
        return { width, height, data: new Uint8Array(width * height * 4) };
      }
      const { width, height } = image;
      const owner = {};
      const id = copyOf(owner, image, 0, 0, width, height, width, height, false);
      if (id === 0) return null;
      flush();
      try {
        const data = lent.canvasRead(id, 0, 0, width, height);
        return data === undefined ? null : { width, height, data };
      } finally {
        // Its memory is free before the owner is collected.
        put2(id, RESET, 0, 0);
      }
    };
    return {
      CanvasRenderingContext2D, OffscreenCanvasRenderingContext2D, CanvasGradient, CanvasPattern, Path2D, TextMetrics,
      ImageBitmap, ImageBitmapRenderingContext, OffscreenCanvas, createImageBitmap, flush, leaves, resized, pixelsOf, parseFont,
      handOver,
      // For messages. Pixels are those that script gets.
      isBitmap: (v) => bitmapOf(v) !== undefined,
      bitmapParts(bitmap) {
        const { id, width, height } = bitmapOf(bitmap);
        if (id === 0) throw new DOMException('an ImageBitmap has been closed', 'DataCloneError');
        flush();
        return [width, height, lent.canvasRead(id, 0, 0, width, height) ?? null];
      },
      closeBitmap: (bitmap) => apply(close, bitmap, []),
      bitmapFrom,
      isOffscreen: (v) => isOffscreen(v),
      canvasParts: (canvas) => partsOf(canvas),
      leaveCanvas: (canvas) => leave(canvas),
      canvasFrom(width, height, pipe) {
        const canvas = new OffscreenCanvas(width, height);
        return pipe === null ? canvas : linkTo(canvas, pipe);
      },
      sweep() {
        for (const { 0: pipe, 1: weak } of each(elements)) {
          if (weak.deref() !== undefined) continue;
          elements.delete(pipe);
          work().closePipe(pipe);
        }
        for (const link of each(activeLinks)) if (link.canvas.deref() === undefined) unlink(link);
      },
      // At the end of a task: elements get what was drawn for them.
      sendFrames() {
        for (const link of each(activeLinks)) {
          const canvas = link.canvas.deref();
          if (canvas === undefined) continue;
          const c = contexts.get(canvas);
          if (c !== undefined && lent.canvasFresh(c.id)) sendFrame(canvas, link);
        }
      },
      // Whether a frame is on its way. `then` is called when none is any more.
      isBusy(then) {
        for (const link of each(activeLinks)) {
          if (link.busy) {
            onFree = () => {
              onFree = null;
              then();
            };
            return true;
          }
        }
        return false;
      },
      getContext: (canvas, type, options) => contextOf(canvas, type, options, CanvasRenderingContext2D),
      capture(canvas, track, last = 0) {
        flush();
        const c = contexts.get(canvas);
        c?.present?.();
        if (c) return lent.canvasFrame(c.id, track, last);
      },
      toDataURL(canvas, type, quality) {
        const file = encoded(canvas, type, quality);
        if (file === undefined) return 'data:,';
        const { 0: kind, 1: bytes } = file;
        const parts = [];
        // Whole groups of three bytes, so that the parts fit together.
        for (let i = 0; i < bytes.length; i += 24_576) {
          listPush(parts, rare(8).btoa(apply(String.fromCharCode, null, bytes.subarray(i, i + 24_576))));
        }
        return `data:${kind};base64,${parts.join('')}`;
      },
      toBlob(canvas, callback, type, quality) {
        callback = callbackArg(callback);
        const blob = blobOf(encoded(canvas, type, quality));
        later(() => callback(blob));
      },
    };
  };
  let canvasParts;
  const canvas2d = () => canvasParts ??= makeCanvas();
  // Hosts that do not draw have none of these, so that pages look for another
  // way.
  let drawsCanvas = false;
  let drawsWebGL = false;
  const exposeCanvas = () => {
    drawsCanvas = native.drawsCanvas();
    if (!drawsCanvas) return;
    lazy('CanvasRenderingContext2D OffscreenCanvasRenderingContext2D CanvasGradient CanvasPattern Path2D TextMetrics '
      + 'ImageBitmap ImageBitmapRenderingContext OffscreenCanvas createImageBitmap', (name) => canvas2d()[name]);
    // Asks only whether there is a way: nothing is opened before the first context.
    drawsWebGL = native.drawsWebGL();
    if (!drawsWebGL) return;
    lazy('WebGLRenderingContext WebGL2RenderingContext WebGLVertexArrayObject WebGLSampler WebGLQuery WebGLSync WebGLTransformFeedback '
      + 'WebGLObject WebGLBuffer WebGLTexture WebGLRenderbuffer WebGLFramebuffer WebGLShader WebGLProgram '
      + 'WebGLUniformLocation WebGLActiveInfo WebGLShaderPrecisionFormat WebGLContextEvent', (name) => webgl().interfaces[name]);
  };
