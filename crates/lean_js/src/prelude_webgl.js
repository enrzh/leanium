  // ===== prelude_webgl.js: WebGL 1 =====

  // Made with the first context, or when a page asks for one of its interfaces.
  // The host has the state and checks every call; here arguments are converted
  // and objects get numbers.
  const makeWebGL = () => {
    const lent = native.part(1);
    // The numbers that the host knows its calls by: `calls.rs` of `lean_paint` has the same list.
    const C = create(null);
    listEach(('fail getError resize sync lose create remove is '
      + 'activeTexture attachShader bindAttribLocation bindBuffer bindFramebuffer bindRenderbuffer bindTexture '
      + 'blendColor blendEquation blendFunc bufferData bufferSubData checkFramebufferStatus clear clearColor '
      + 'clearDepth clearStencil colorMask compileShader copyTexImage2D copyTexSubImage2D cullFace depthFunc depthMask '
      + 'depthRange detachShader enable drawArrays drawElements vertexAttribArray finish framebufferRenderbuffer '
      + 'framebufferTexture2D frontFace generateMipmap getActiveAttrib getActiveUniform getAttribLocation '
      + 'getBufferParameter getParameter getFramebufferAttachmentParameter getProgramParameter getProgramInfoLog '
      + 'getRenderbufferParameter getShaderParameter getShaderInfoLog getShaderSource getTexParameter getUniform '
      + 'getUniformLocation getVertexAttrib getVertexAttribOffset hint isEnabled lineWidth linkProgram pixelStorei '
      + 'polygonOffset readPixels renderbufferStorage sampleCoverage scissor shaderSource stencilFunc stencilMask '
      + 'stencilOp texImage2D texSubImage2D texParameter uniform useProgram validateProgram vertexAttrib '
      + 'vertexAttribPointer viewport getAttachedShaders').split(' '), (name, i) => { C[name] = i; });
    const INVALID_ENUM = 0x500;
    const INVALID_VALUE = 0x501;
    const INVALID_OPERATION = 0x502;
    const BOTH = 0x408; // FRONT_AND_BACK
    const illegalKey = (key) => { if (key !== only) throw new TypeError('Illegal constructor'); };

    // ----- objects -----

    // What script holds -> `{ s, life, kind, id, deleted }`, for a location `{ s, life, serial, at }`.
    const inner = new WeakMap();
    const object = (name) => {
      const Made = { [name]: class { constructor(key) { illegalKey(key); } } }[name];
      tag(Made, name);
      return Made;
    };
    const WebGLObject = object('WebGLObject');
    const child = (name) => {
      const Made = { [name]: class extends WebGLObject {} }[name];
      tag(Made, name);
      return Made;
    };
    // In the order of `kind` in `context.rs`.
    const kinds = listMap(['WebGLBuffer', 'WebGLTexture', 'WebGLRenderbuffer', 'WebGLFramebuffer', 'WebGLShader', 'WebGLProgram'], child);
    const BUFFER = 0;
    const TEXTURE = 1;
    const RENDER = 2;
    const FRAME = 3;
    const SHADER = 4;
    const PROGRAM = 5;
    const WebGLUniformLocation = object('WebGLUniformLocation');
    const facts = (name, keys) => {
      const Made = object(name);
      for (const key of each(keys)) {
        defineProperty(Made.prototype, key, {
          get: { [key]() { return inner.get(this)[key]; } }[key], enumerable: true, configurable: true,
        });
      }
      return (values) => {
        const made = new Made(only);
        inner.set(made, values);
        return made;
      };
    };
    const infoOf = facts('WebGLActiveInfo', ['name', 'size', 'type']);
    const precisionOf = facts('WebGLShaderPrecisionFormat', ['rangeMin', 'rangeMax', 'precision']);
    class WebGLContextEvent extends Event {
      #message;
      constructor(type, init) {
        super(type, init);
        this.#message = `${init?.statusMessage ?? ''}`;
      }
      get statusMessage() { return this.#message; }
    }
    tag(WebGLContextEvent);

    // ----- contexts -----

    const states = new WeakMap(); // context -> its state
    const stateOf = (context) => {
      const s = states.get(context);
      if (s === undefined) throw new TypeError('Illegal invocation');
      return s;
    };
    // Those that were drawn on since the last look. They stay alive until then.
    const drawn = new Set();
    const run = (s, code, data, ...numbers) => (s.lost ? null : lent.gl(s.id, code, data, ...each(numbers)));
    const paint = (s, code, ...numbers) => {
      if (s.lost) return;
      if (!drawn.has(s)) {
        drawn.add(s);
        lent.glPending();
      }
      lent.gl(s.id, code, null, ...each(numbers));
    };
    const fail = (s, error) => { run(s, C.fail, null, error); };
    const lose = (s, restorable) => {
      if (s.lost) return;
      s.lost = true;
      s.restorable = false;
      drawn.delete(s);
      later(() => {
        const event = new WebGLContextEvent('webglcontextlost', { cancelable: true });
        dispatch(s.canvas, event, true);
        s.restorable = restorable && event.defaultPrevented;
      });
    };
    const show = (s) => {
      if (drawn.delete(s) && !lent.glShow(s.id)) lose(s, false);
    };
    const open = (s, width, height) => {
      const a = s.attributes;
      const size = lent.glOpen(s.id, width, height, a.alpha, a.depth, a.stencil, a.premultipliedAlpha, a.preserveDrawingBuffer);
      if (size === undefined) return false;
      s.size = size;
      s.lost = false;
      s.life++;
      s.objects = listMap(kinds, () => new Map());
      s.extensions = create(null);
      s.unpack = [0, 0];
      // An empty one is seen, too.
      drawn.add(s);
      lent.glPending();
      return true;
    };

    // The number of an object for the host: 0 for null, -1 for one that it must not get.
    const idOf = (s, value, kind, needed = false) => {
      if (value === null || value === undefined) {
        if (needed) throw new TypeError(`the value is not a ${kinds[kind].name}`);
        return 0;
      }
      const o = inner.get(value);
      if (o === undefined || o.kind !== kind) throw new TypeError(`the value is not a ${kinds[kind].name}`);
      if (o.s !== s || o.life !== s.life || o.deleted && kind < SHADER) {
        fail(s, INVALID_OPERATION);
        return -1;
      }
      return o.id;
    };
    let last = 0;
    const make = (s, kind, what = 0) => {
      const made = new kinds[kind](only);
      const id = ++last;
      inner.set(made, { s, life: s.life, kind, id, deleted: false });
      if (s.lost) return made;
      run(s, C.create, null, kind, id, what);
      s.objects[kind].set(id, made);
      return made;
    };
    const drop = (s, kind, value) => {
      if (value === null || value === undefined) return;
      const o = inner.get(value);
      if (o === undefined || o.kind !== kind) throw new TypeError(`the value is not a ${kinds[kind].name}`);
      if (o.s !== s || o.life !== s.life) return fail(s, INVALID_OPERATION);
      if (o.deleted) return;
      o.deleted = true;
      run(s, C.remove, null, kind, o.id);
      // Those that are in use can still be asked for.
      if (kind < SHADER) s.objects[kind].delete(o.id);
    };
    const is = (s, kind, value) => {
      const o = value === null || value === undefined ? undefined : inner.get(value);
      return o !== undefined && o.kind === kind && o.s === s && o.life === s.life && !o.deleted && run(s, C.is, null, kind, o.id) === true;
    };
    const objectOf = (s, kind, id) => s.objects[kind].get(id) ?? null;

    // ----- numbers and lists -----

    const isBytes = (v) => ArrayBuffer.isView(v) || v instanceof ArrayBuffer;
    const size = (v) => { v = Math.trunc(Number(v)); return Number.isFinite(v) ? v : 0; };
    const floatsOf = (v) => (v instanceof Float32Array ? v : new Float32Array(v));
    const intsOf = (v) => (v instanceof Int32Array ? v : new Int32Array(v));
    const uniform = (s, location, integers, cols, rows, data, ...numbers) => {
      if (location === null || location === undefined || s.lost) return;
      const at = inner.get(location);
      if (at?.serial === undefined) throw new TypeError('the value is not a WebGLUniformLocation');
      if (at.s !== s || at.life !== s.life) return fail(s, INVALID_OPERATION);
      lent.gl(s.id, C.uniform, data, at.serial, at.at, integers, cols, rows, ...each(numbers));
    };
    const matrix = (context, location, transpose, value, side) => {
      const s = stateOf(context);
      value = floatsOf(value);
      if (transpose) return fail(s, INVALID_VALUE);
      uniform(s, location, 0, side, side, value);
    };
    const attribute = (context, index, v) => {
      const s = stateOf(context);
      run(s, C.vertexAttrib, null, index >>> 0, v[0], v[1] ?? 0, v[2] ?? 0, v[3] ?? 1);
    };
    const attributeList = (context, index, v, count) => {
      v = floatsOf(v);
      if (v.length < count) return fail(stateOf(context), INVALID_VALUE);
      attribute(context, index, v.subarray(0, count));
    };

    // ----- pictures -----

    // Whether an array is of the kind that a type of pixels needs.
    const suits = (type, v) => {
      if (type === 0x1401) return v instanceof Uint8Array || v instanceof Uint8ClampedArray;
      if (type === 0x8033 || type === 0x8034 || type === 0x8363) return v instanceof Uint16Array;
      return true;
    };
    // `{ width, height, data }` of something that script draws with, or null if it is not there. Its colors are not
    // multiplied by alpha.
    const pictureOf = (source) => {
      if (source instanceof the('ImageData')) return source;
      return canvas2d().pixelsOf(source);
    };
    // Flipping and multiplying do not apply to an `ImageBitmap`, which was made as it should be.
    const asItIs = (s, source, f) => {
      const bitmap = source instanceof canvas2d().ImageBitmap && (s.unpack[0] || s.unpack[1]);
      const set = (flip, multiply) => {
        run(s, C.pixelStorei, null, 0x9240, flip);
        run(s, C.pixelStorei, null, 0x9241, multiply);
      };
      if (bitmap) set(0, 0);
      f();
      if (bitmap) set(s.unpack[0], s.unpack[1]);
    };

    // ----- extensions -----

    const extensions = {
      OES_element_index_uint: () => ({}),
      OES_standard_derivatives: () => ({ FRAGMENT_SHADER_DERIVATIVE_HINT_OES: 0x8b8b }),
      WEBGL_lose_context: (s) => ({
        loseContext() {
          if (s.lost) return void lent.gl(s.id, C.fail, null, INVALID_OPERATION);
          run(s, C.lose, null);
          lose(s, true);
        },
        restoreContext() {
          if (!s.lost || !s.restorable) return void lent.gl(s.id, C.fail, null, INVALID_OPERATION);
          s.restorable = false;
          later(() => {
            if (!s.lost || !open(s, s.canvas.width, s.canvas.height)) return;
            dispatch(s.canvas, new WebGLContextEvent('webglcontextrestored'), true);
          });
        },
      }),
    };

    // ----- getParameter -----

    const texts = { __proto__: null, 0x1f00: 'Leanium', 0x1f01: 'Leanium WebGL', 0x1f02: 'WebGL 1.0', 0x8b8c: 'WebGL GLSL ES 1.0' };
    const named = {
      __proto__: null, 0x8b8d: PROGRAM, 0x8894: BUFFER, 0x8895: BUFFER, 0x8069: TEXTURE, 0x8514: TEXTURE, 0x8ca6: FRAME, 0x8ca7: RENDER,
    };
    const listed = {
      __proto__: null, 0x846d: Float32Array, 0x846e: Float32Array, 0x8005: Float32Array, 0xc22: Float32Array, 0xb70: Float32Array,
      0xba2: Int32Array, 0xc10: Int32Array, 0xd3a: Int32Array,
    };

    class WebGLRenderingContext {
      constructor(key, s) {
        illegalKey(key);
        states.set(this, s);
      }
      get canvas() { return stateOf(this).canvas; }
      get drawingBufferWidth() { return stateOf(this).size[0]; }
      get drawingBufferHeight() { return stateOf(this).size[1]; }
      getContextAttributes() {
        const s = stateOf(this);
        return s.lost ? null : { ...s.attributes };
      }
      isContextLost() { return stateOf(this).lost; }
      getSupportedExtensions() { return stateOf(this).lost ? null : Object.keys(extensions); }
      getExtension(name) {
        const s = stateOf(this);
        name = `${name}`.toLowerCase();
        const key = listFind(Object.keys(extensions), (k) => k.toLowerCase() === name);
        if (key === undefined || s.lost) return null;
        return s.extensions[key] ??= extensions[key](s);
      }
      getError() {
        const s = stateOf(this);
        const error = lent.gl(s.id, C.getError, null) ?? 0;
        // The host found out first.
        if (error === 0x9242) lose(s, false);
        return error;
      }

      // ----- state -----
      activeTexture(unit) { run(stateOf(this), C.activeTexture, null, unit >>> 0); }
      blendColor(r, g, b, a) { run(stateOf(this), C.blendColor, null, r, g, b, a); }
      blendEquation(mode) { run(stateOf(this), C.blendEquation, null, mode >>> 0, mode >>> 0); }
      blendEquationSeparate(rgb, alpha) { run(stateOf(this), C.blendEquation, null, rgb >>> 0, alpha >>> 0); }
      blendFunc(from, to) { run(stateOf(this), C.blendFunc, null, from >>> 0, to >>> 0, from >>> 0, to >>> 0); }
      blendFuncSeparate(from, to, fromAlpha, toAlpha) {
        run(stateOf(this), C.blendFunc, null, from >>> 0, to >>> 0, fromAlpha >>> 0, toAlpha >>> 0);
      }
      clearColor(r, g, b, a) { run(stateOf(this), C.clearColor, null, r, g, b, a); }
      clearDepth(depth) { run(stateOf(this), C.clearDepth, null, depth); }
      clearStencil(value) { run(stateOf(this), C.clearStencil, null, value | 0); }
      colorMask(r, g, b, a) { run(stateOf(this), C.colorMask, null, r ? 1 : 0, g ? 1 : 0, b ? 1 : 0, a ? 1 : 0); }
      cullFace(face) { run(stateOf(this), C.cullFace, null, face >>> 0); }
      depthFunc(func) { run(stateOf(this), C.depthFunc, null, func >>> 0); }
      depthMask(on) { run(stateOf(this), C.depthMask, null, on ? 1 : 0); }
      depthRange(near, far) { run(stateOf(this), C.depthRange, null, near, far); }
      disable(name) { run(stateOf(this), C.enable, null, name >>> 0, 0); }
      enable(name) { run(stateOf(this), C.enable, null, name >>> 0, 1); }
      isEnabled(name) { return run(stateOf(this), C.isEnabled, null, name >>> 0) ?? false; }
      flush() { run(stateOf(this), C.sync, null); }
      finish() { run(stateOf(this), C.finish, null); }
      frontFace(way) { run(stateOf(this), C.frontFace, null, way >>> 0); }
      hint(target, mode) {
        const s = stateOf(this);
        if (target >>> 0 === 0x8b8b && !s.extensions.OES_standard_derivatives) return fail(s, INVALID_ENUM);
        run(s, C.hint, null, target >>> 0, mode >>> 0);
      }
      lineWidth(width) { run(stateOf(this), C.lineWidth, null, width); }
      pixelStorei(name, value) {
        const s = stateOf(this);
        name >>>= 0;
        value |= 0;
        if (name === 0x9240) s.unpack[0] = value;
        if (name === 0x9241) s.unpack[1] = value;
        run(s, C.pixelStorei, null, name, value);
      }
      polygonOffset(factor, units) { run(stateOf(this), C.polygonOffset, null, factor, units); }
      sampleCoverage(value, invert) { run(stateOf(this), C.sampleCoverage, null, value, invert ? 1 : 0); }
      scissor(x, y, width, height) { run(stateOf(this), C.scissor, null, x | 0, y | 0, width | 0, height | 0); }
      viewport(x, y, width, height) { run(stateOf(this), C.viewport, null, x | 0, y | 0, width | 0, height | 0); }
      stencilFunc(func, reference, mask) { run(stateOf(this), C.stencilFunc, null, BOTH, func >>> 0, reference | 0, mask >>> 0); }
      stencilFuncSeparate(face, func, reference, mask) {
        run(stateOf(this), C.stencilFunc, null, face >>> 0, func >>> 0, reference | 0, mask >>> 0);
      }
      stencilMask(mask) { run(stateOf(this), C.stencilMask, null, BOTH, mask >>> 0); }
      stencilMaskSeparate(face, mask) { run(stateOf(this), C.stencilMask, null, face >>> 0, mask >>> 0); }
      stencilOp(failed, far, pass) { run(stateOf(this), C.stencilOp, null, BOTH, failed >>> 0, far >>> 0, pass >>> 0); }
      stencilOpSeparate(face, failed, far, pass) {
        run(stateOf(this), C.stencilOp, null, face >>> 0, failed >>> 0, far >>> 0, pass >>> 0);
      }
      getParameter(name) {
        const s = stateOf(this);
        name >>>= 0;
        if (s.lost) return null;
        if (name in texts) return texts[name];
        if (name === 0x86a3) return new Uint32Array(0); // COMPRESSED_TEXTURE_FORMATS
        if (name === 0x8b8b && !s.extensions.OES_standard_derivatives) return fail(s, INVALID_ENUM), null;
        const value = run(s, C.getParameter, null, name) ?? null;
        if (value === null) return null;
        if (name in named) return objectOf(s, named[name], value);
        if (name in listed) return new listed[name](value);
        return name === 0xc23 ? listMap(value, Boolean) : value; // COLOR_WRITEMASK
      }

      // ----- buffers and attributes -----
      createBuffer() { return make(stateOf(this), BUFFER); }
      deleteBuffer(buffer) { drop(stateOf(this), BUFFER, buffer); }
      isBuffer(buffer) { return is(stateOf(this), BUFFER, buffer); }
      bindBuffer(target, buffer) {
        const s = stateOf(this);
        const id = idOf(s, buffer, BUFFER);
        if (id >= 0) run(s, C.bindBuffer, null, target >>> 0, id);
      }
      bufferData(target, data, usage) {
        const s = stateOf(this);
        if (isBytes(data)) run(s, C.bufferData, data, target >>> 0, usage >>> 0, 0);
        else if (data === null) fail(s, INVALID_VALUE);
        else run(s, C.bufferData, null, target >>> 0, usage >>> 0, size(data));
      }
      bufferSubData(target, offset, data) {
        const s = stateOf(this);
        if (!isBytes(data)) throw new TypeError('the data is not a buffer');
        run(s, C.bufferSubData, data, target >>> 0, size(offset));
      }
      getBufferParameter(target, name) { return run(stateOf(this), C.getBufferParameter, null, target >>> 0, name >>> 0); }
      enableVertexAttribArray(index) { run(stateOf(this), C.vertexAttribArray, null, index >>> 0, 1); }
      disableVertexAttribArray(index) { run(stateOf(this), C.vertexAttribArray, null, index >>> 0, 0); }
      vertexAttrib1f(index, x) { attribute(this, index, [x]); }
      vertexAttrib2f(index, x, y) { attribute(this, index, [x, y]); }
      vertexAttrib3f(index, x, y, z) { attribute(this, index, [x, y, z]); }
      vertexAttrib4f(index, x, y, z, w) { attribute(this, index, [x, y, z, w]); }
      vertexAttrib1fv(index, values) { attributeList(this, index, values, 1); }
      vertexAttrib2fv(index, values) { attributeList(this, index, values, 2); }
      vertexAttrib3fv(index, values) { attributeList(this, index, values, 3); }
      vertexAttrib4fv(index, values) { attributeList(this, index, values, 4); }
      vertexAttribPointer(index, count, type, normalized, stride, offset) {
        run(stateOf(this), C.vertexAttribPointer, null, index >>> 0, count | 0, type >>> 0, normalized ? 1 : 0, stride | 0, size(offset));
      }
      getVertexAttrib(index, name) {
        const s = stateOf(this);
        const value = run(s, C.getVertexAttrib, null, index >>> 0, name >>> 0);
        if (value === null) return null;
        if (name === 0x889f) return objectOf(s, BUFFER, value);
        return name === 0x8626 ? new Float32Array(value) : value;
      }
      getVertexAttribOffset(index, name) {
        const s = stateOf(this);
        if (name !== 0x8645) return fail(s, INVALID_ENUM), 0;
        return run(s, C.getVertexAttribOffset, null, index >>> 0) ?? 0;
      }

      // ----- shaders and programs -----
      createShader(type) {
        const s = stateOf(this);
        type >>>= 0;
        if (type !== 0x8b30 && type !== 0x8b31) return fail(s, INVALID_ENUM), null;
        return make(s, SHADER, type);
      }
      deleteShader(shader) { drop(stateOf(this), SHADER, shader); }
      isShader(shader) { return is(stateOf(this), SHADER, shader); }
      shaderSource(shader, source) {
        const s = stateOf(this);
        const id = idOf(s, shader, SHADER, true);
        source = `${source}`;
        if (id > 0) run(s, C.shaderSource, source, id);
      }
      compileShader(shader) {
        const s = stateOf(this);
        const id = idOf(s, shader, SHADER, true);
        if (id > 0) run(s, C.compileShader, null, id, s.extensions.OES_standard_derivatives ? 1 : 0);
      }
      getShaderParameter(shader, name) {
        const s = stateOf(this);
        const id = idOf(s, shader, SHADER, true);
        return id > 0 ? run(s, C.getShaderParameter, null, id, name >>> 0) : null;
      }
      getShaderInfoLog(shader) {
        const s = stateOf(this);
        const id = idOf(s, shader, SHADER, true);
        return id > 0 ? run(s, C.getShaderInfoLog, null, id) : null;
      }
      getShaderSource(shader) {
        const s = stateOf(this);
        const id = idOf(s, shader, SHADER, true);
        return id > 0 ? run(s, C.getShaderSource, null, id) : null;
      }
      getShaderPrecisionFormat(stage, type) {
        const s = stateOf(this);
        stage >>>= 0;
        type >>>= 0;
        if ((stage !== 0x8b30 && stage !== 0x8b31) || type < 0x8df0 || type > 0x8df5) return fail(s, INVALID_ENUM), null;
        if (s.lost) return null;
        // Numbers are floats with 32 bits, whatever the shader says. So are integers.
        if (type < 0x8df3) return precisionOf({ rangeMin: 127, rangeMax: 127, precision: 23 });
        return precisionOf({ rangeMin: 24, rangeMax: 24, precision: 0 });
      }
      createProgram() { return make(stateOf(this), PROGRAM); }
      deleteProgram(program) { drop(stateOf(this), PROGRAM, program); }
      isProgram(program) { return is(stateOf(this), PROGRAM, program); }
      attachShader(program, shader) {
        const s = stateOf(this);
        const a = idOf(s, program, PROGRAM, true);
        const b = idOf(s, shader, SHADER, true);
        if (a > 0 && b > 0) run(s, C.attachShader, null, a, b);
      }
      detachShader(program, shader) {
        const s = stateOf(this);
        const a = idOf(s, program, PROGRAM, true);
        const b = idOf(s, shader, SHADER, true);
        if (a > 0 && b > 0) run(s, C.detachShader, null, a, b);
      }
      getAttachedShaders(program) {
        const s = stateOf(this);
        const id = idOf(s, program, PROGRAM, true);
        const list = id > 0 ? run(s, C.getAttachedShaders, null, id) : null;
        return list === null ? null : listMap(list, (n) => objectOf(s, SHADER, n));
      }
      linkProgram(program) {
        const s = stateOf(this);
        const id = idOf(s, program, PROGRAM, true);
        if (id > 0) run(s, C.linkProgram, null, id);
      }
      validateProgram(program) {
        const s = stateOf(this);
        const id = idOf(s, program, PROGRAM, true);
        if (id > 0) run(s, C.validateProgram, null, id);
      }
      useProgram(program) {
        const s = stateOf(this);
        const id = idOf(s, program, PROGRAM);
        if (id >= 0) run(s, C.useProgram, null, id);
      }
      getProgramParameter(program, name) {
        const s = stateOf(this);
        const id = idOf(s, program, PROGRAM, true);
        return id > 0 ? run(s, C.getProgramParameter, null, id, name >>> 0) : null;
      }
      getProgramInfoLog(program) {
        const s = stateOf(this);
        const id = idOf(s, program, PROGRAM, true);
        return id > 0 ? run(s, C.getProgramInfoLog, null, id) : null;
      }
      bindAttribLocation(program, index, name) {
        const s = stateOf(this);
        const id = idOf(s, program, PROGRAM, true);
        name = `${name}`;
        if (id > 0) run(s, C.bindAttribLocation, name, id, index >>> 0);
      }
      getAttribLocation(program, name) {
        const s = stateOf(this);
        const id = idOf(s, program, PROGRAM, true);
        name = `${name}`;
        return (id > 0 ? run(s, C.getAttribLocation, name, id) : null) ?? -1;
      }
      getActiveAttrib(program, index) {
        const s = stateOf(this);
        const id = idOf(s, program, PROGRAM, true);
        const info = id > 0 ? run(s, C.getActiveAttrib, null, id, index >>> 0) : null;
        return info === null ? null : infoOf({ name: info[0], size: info[1], type: info[2] });
      }
      getActiveUniform(program, index) {
        const s = stateOf(this);
        const id = idOf(s, program, PROGRAM, true);
        const info = id > 0 ? run(s, C.getActiveUniform, null, id, index >>> 0) : null;
        return info === null ? null : infoOf({ name: info[0], size: info[1], type: info[2] });
      }
      getUniformLocation(program, name) {
        const s = stateOf(this);
        const id = idOf(s, program, PROGRAM, true);
        name = `${name}`;
        const found = id > 0 ? run(s, C.getUniformLocation, name, id) : null;
        if (found === null) return null;
        const location = new WebGLUniformLocation(only);
        inner.set(location, { s, life: s.life, serial: found[0], at: found[1] });
        return location;
      }
      getUniform(program, location) {
        const s = stateOf(this);
        const id = idOf(s, program, PROGRAM, true);
        const at = inner.get(location);
        if (at?.serial === undefined) throw new TypeError('the value is not a WebGLUniformLocation');
        if (at.s !== s || at.life !== s.life) return fail(s, INVALID_OPERATION), null;
        const found = id > 0 ? run(s, C.getUniform, null, id, at.serial, at.at) : null;
        if (found === null) return null;
        const type = found[0];
        const values = listSlice(found, 1);
        if (type === 0x8b56) return values[0] !== 0;
        if (values.length === 1) return values[0];
        if (type >= 0x8b57 && type <= 0x8b59) return listMap(values, Boolean);
        return type >= 0x8b53 && type <= 0x8b55 ? new Int32Array(values) : new Float32Array(values);
      }
      uniform1f(location, x) { uniform(stateOf(this), location, 0, 1, 1, null, x); }
      uniform2f(location, x, y) { uniform(stateOf(this), location, 0, 1, 2, null, x, y); }
      uniform3f(location, x, y, z) { uniform(stateOf(this), location, 0, 1, 3, null, x, y, z); }
      uniform4f(location, x, y, z, w) { uniform(stateOf(this), location, 0, 1, 4, null, x, y, z, w); }
      uniform1i(location, x) { uniform(stateOf(this), location, 1, 1, 1, null, x | 0); }
      uniform2i(location, x, y) { uniform(stateOf(this), location, 1, 1, 2, null, x | 0, y | 0); }
      uniform3i(location, x, y, z) { uniform(stateOf(this), location, 1, 1, 3, null, x | 0, y | 0, z | 0); }
      uniform4i(location, x, y, z, w) { uniform(stateOf(this), location, 1, 1, 4, null, x | 0, y | 0, z | 0, w | 0); }
      uniform1fv(location, v) { uniform(stateOf(this), location, 0, 1, 1, floatsOf(v)); }
      uniform2fv(location, v) { uniform(stateOf(this), location, 0, 1, 2, floatsOf(v)); }
      uniform3fv(location, v) { uniform(stateOf(this), location, 0, 1, 3, floatsOf(v)); }
      uniform4fv(location, v) { uniform(stateOf(this), location, 0, 1, 4, floatsOf(v)); }
      uniform1iv(location, v) { uniform(stateOf(this), location, 1, 1, 1, intsOf(v)); }
      uniform2iv(location, v) { uniform(stateOf(this), location, 1, 1, 2, intsOf(v)); }
      uniform3iv(location, v) { uniform(stateOf(this), location, 1, 1, 3, intsOf(v)); }
      uniform4iv(location, v) { uniform(stateOf(this), location, 1, 1, 4, intsOf(v)); }
      uniformMatrix2fv(location, transpose, value) { matrix(this, location, transpose, value, 2); }
      uniformMatrix3fv(location, transpose, value) { matrix(this, location, transpose, value, 3); }
      uniformMatrix4fv(location, transpose, value) { matrix(this, location, transpose, value, 4); }

      // ----- textures -----
      createTexture() { return make(stateOf(this), TEXTURE); }
      deleteTexture(texture) { drop(stateOf(this), TEXTURE, texture); }
      isTexture(texture) { return is(stateOf(this), TEXTURE, texture); }
      bindTexture(target, texture) {
        const s = stateOf(this);
        const id = idOf(s, texture, TEXTURE);
        if (id >= 0) run(s, C.bindTexture, null, target >>> 0, id);
      }
      texParameteri(target, name, value) { run(stateOf(this), C.texParameter, null, target >>> 0, name >>> 0, value >>> 0); }
      texParameterf(target, name, value) { run(stateOf(this), C.texParameter, null, target >>> 0, name >>> 0, value >>> 0); }
      getTexParameter(target, name) { return run(stateOf(this), C.getTexParameter, null, target >>> 0, name >>> 0); }
      generateMipmap(target) { run(stateOf(this), C.generateMipmap, null, target >>> 0); }
      texImage2D(target, level, internal, ...rest) {
        const s = stateOf(this);
        target >>>= 0;
        level |= 0;
        internal |= 0;
        if (rest.length >= 6) {
          const { 0: width, 1: height, 2: border, 3: format, 4: type, 5: pixels = null } = rest;
          if (pixels !== null && !ArrayBuffer.isView(pixels)) throw new TypeError('the pixels are not an array');
          if (pixels !== null && !suits(type >>> 0, pixels)) return fail(s, INVALID_OPERATION);
          run(s, C.texImage2D, pixels, target, level, internal, width | 0, height | 0, border | 0, format >>> 0, type >>> 0, 0);
          return;
        }
        if (rest.length < 3) throw new TypeError('there are not enough arguments');
        const { 0: format, 1: type, 2: source } = rest;
        const picture = pictureOf(source);
        if (picture === null) return fail(s, INVALID_VALUE);
        asItIs(s, source, () => {
          run(s, C.texImage2D, picture.data, target, level, internal, picture.width, picture.height, 0, format >>> 0, type >>> 0, 1);
        });
      }
      texSubImage2D(target, level, x, y, ...rest) {
        const s = stateOf(this);
        target >>>= 0;
        level |= 0;
        x |= 0;
        y |= 0;
        if (rest.length >= 5) {
          const { 0: width, 1: height, 2: format, 3: type, 4: pixels } = rest;
          if (pixels === null || pixels === undefined) return fail(s, INVALID_VALUE);
          if (!ArrayBuffer.isView(pixels)) throw new TypeError('the pixels are not an array');
          if (!suits(type >>> 0, pixels)) return fail(s, INVALID_OPERATION);
          run(s, C.texSubImage2D, pixels, target, level, x, y, width | 0, height | 0, format >>> 0, type >>> 0, 0);
          return;
        }
        if (rest.length < 3) throw new TypeError('there are not enough arguments');
        const { 0: format, 1: type, 2: source } = rest;
        const picture = pictureOf(source);
        if (picture === null) return fail(s, INVALID_VALUE);
        asItIs(s, source, () => {
          run(s, C.texSubImage2D, picture.data, target, level, x, y, picture.width, picture.height, format >>> 0, type >>> 0, 1);
        });
      }
      // There are no formats for these.
      compressedTexImage2D() { fail(stateOf(this), INVALID_ENUM); }
      compressedTexSubImage2D() { fail(stateOf(this), INVALID_ENUM); }
      copyTexImage2D(target, level, internal, x, y, width, height, border) {
        run(stateOf(this), C.copyTexImage2D, null, target >>> 0, level | 0, internal >>> 0, x | 0, y | 0, width | 0, height | 0, border | 0);
      }
      copyTexSubImage2D(target, level, toX, toY, x, y, width, height) {
        run(stateOf(this), C.copyTexSubImage2D, null, target >>> 0, level | 0, toX | 0, toY | 0, x | 0, y | 0, width | 0, height | 0);
      }

      // ----- framebuffers -----
      createFramebuffer() { return make(stateOf(this), FRAME); }
      deleteFramebuffer(frame) { drop(stateOf(this), FRAME, frame); }
      isFramebuffer(frame) { return is(stateOf(this), FRAME, frame); }
      bindFramebuffer(target, frame) {
        const s = stateOf(this);
        const id = idOf(s, frame, FRAME);
        if (id >= 0) run(s, C.bindFramebuffer, null, target >>> 0, id);
      }
      checkFramebufferStatus(target) {
        const s = stateOf(this);
        return s.lost ? 0x8cdd : run(s, C.checkFramebufferStatus, null, target >>> 0) ?? 0;
      }
      framebufferTexture2D(target, attachment, kind, texture, level) {
        const s = stateOf(this);
        const id = idOf(s, texture, TEXTURE);
        if (id >= 0) run(s, C.framebufferTexture2D, null, target >>> 0, attachment >>> 0, kind >>> 0, id, level | 0);
      }
      framebufferRenderbuffer(target, attachment, kind, render) {
        const s = stateOf(this);
        const id = idOf(s, render, RENDER);
        if (id >= 0) run(s, C.framebufferRenderbuffer, null, target >>> 0, attachment >>> 0, kind >>> 0, id);
      }
      getFramebufferAttachmentParameter(target, attachment, name) {
        const s = stateOf(this);
        target >>>= 0;
        attachment >>>= 0;
        name >>>= 0;
        const value = run(s, C.getFramebufferAttachmentParameter, null, target, attachment, name);
        if (value === null || name !== 0x8cd1) return value;
        const type = run(s, C.getFramebufferAttachmentParameter, null, target, attachment, 0x8cd0);
        return objectOf(s, type === 0x1702 ? TEXTURE : RENDER, value);
      }
      createRenderbuffer() { return make(stateOf(this), RENDER); }
      deleteRenderbuffer(render) { drop(stateOf(this), RENDER, render); }
      isRenderbuffer(render) { return is(stateOf(this), RENDER, render); }
      bindRenderbuffer(target, render) {
        const s = stateOf(this);
        const id = idOf(s, render, RENDER);
        if (id >= 0) run(s, C.bindRenderbuffer, null, target >>> 0, id);
      }
      renderbufferStorage(target, format, width, height) {
        run(stateOf(this), C.renderbufferStorage, null, target >>> 0, format >>> 0, width | 0, height | 0);
      }
      getRenderbufferParameter(target, name) {
        return run(stateOf(this), C.getRenderbufferParameter, null, target >>> 0, name >>> 0);
      }

      // ----- drawing -----
      clear(mask) { paint(stateOf(this), C.clear, mask >>> 0); }
      drawArrays(mode, first, count) { paint(stateOf(this), C.drawArrays, mode >>> 0, first | 0, count | 0); }
      drawElements(mode, count, type, offset) {
        const s = stateOf(this);
        type >>>= 0;
        if (type === 0x1405 && !s.extensions.OES_element_index_uint) return fail(s, INVALID_ENUM);
        paint(s, C.drawElements, mode >>> 0, count | 0, type, size(offset));
      }
      readPixels(x, y, width, height, format, type, pixels) {
        const s = stateOf(this);
        x |= 0;
        y |= 0;
        width |= 0;
        height |= 0;
        format >>>= 0;
        type >>>= 0;
        if (pixels === null || pixels === undefined) return fail(s, INVALID_VALUE);
        if (!ArrayBuffer.isView(pixels)) throw new TypeError('the pixels are not an array');
        if (!suits(type, pixels)) return fail(s, INVALID_OPERATION);
        // Not more than there can be, as some pages give all of their memory.
        const most = Math.min(pixels.byteLength, (Math.max(width, 0) * 4 + 8) * Math.max(height, 0));
        const into = new Uint8Array(pixels.buffer, pixels.byteOffset, most);
        const read = run(s, C.readPixels, into, x, y, width, height, format, type);
        if (read !== null) into.set(read);
      }
    }
    tag(WebGLRenderingContext);
    const list = 'DEPTH_BUFFER_BIT 100 STENCIL_BUFFER_BIT 400 COLOR_BUFFER_BIT 4000 POINTS 0 LINES 1 LINE_LOOP 2 LINE_STRIP 3 TRIANGLES 4 '
      + 'TRIANGLE_STRIP 5 TRIANGLE_FAN 6 ZERO 0 ONE 1 SRC_COLOR 300 ONE_MINUS_SRC_COLOR 301 SRC_ALPHA 302 ONE_MINUS_SRC_ALPHA 303 '
      + 'DST_ALPHA 304 ONE_MINUS_DST_ALPHA 305 DST_COLOR 306 ONE_MINUS_DST_COLOR 307 SRC_ALPHA_SATURATE 308 FUNC_ADD 8006 '
      + 'BLEND_EQUATION 8009 BLEND_EQUATION_RGB 8009 BLEND_EQUATION_ALPHA 883d FUNC_SUBTRACT 800a FUNC_REVERSE_SUBTRACT 800b '
      + 'BLEND_DST_RGB 80c8 BLEND_SRC_RGB 80c9 BLEND_DST_ALPHA 80ca BLEND_SRC_ALPHA 80cb CONSTANT_COLOR 8001 ONE_MINUS_CONSTANT_COLOR 8002 '
      + 'CONSTANT_ALPHA 8003 ONE_MINUS_CONSTANT_ALPHA 8004 BLEND_COLOR 8005 ARRAY_BUFFER 8892 ELEMENT_ARRAY_BUFFER 8893 '
      + 'ARRAY_BUFFER_BINDING 8894 ELEMENT_ARRAY_BUFFER_BINDING 8895 STREAM_DRAW 88e0 STATIC_DRAW 88e4 DYNAMIC_DRAW 88e8 BUFFER_SIZE 8764 '
      + 'BUFFER_USAGE 8765 CURRENT_VERTEX_ATTRIB 8626 FRONT 404 BACK 405 FRONT_AND_BACK 408 CULL_FACE b44 BLEND be2 DITHER bd0 '
      + 'STENCIL_TEST b90 DEPTH_TEST b71 SCISSOR_TEST c11 POLYGON_OFFSET_FILL 8037 SAMPLE_ALPHA_TO_COVERAGE 809e SAMPLE_COVERAGE 80a0 '
      + 'NO_ERROR 0 INVALID_ENUM 500 INVALID_VALUE 501 INVALID_OPERATION 502 OUT_OF_MEMORY 505 CW 900 CCW 901 LINE_WIDTH b21 '
      + 'ALIASED_POINT_SIZE_RANGE 846d ALIASED_LINE_WIDTH_RANGE 846e CULL_FACE_MODE b45 FRONT_FACE b46 DEPTH_RANGE b70 DEPTH_WRITEMASK b72 '
      + 'DEPTH_CLEAR_VALUE b73 DEPTH_FUNC b74 STENCIL_CLEAR_VALUE b91 STENCIL_FUNC b92 STENCIL_FAIL b94 STENCIL_PASS_DEPTH_FAIL b95 '
      + 'STENCIL_PASS_DEPTH_PASS b96 STENCIL_REF b97 STENCIL_VALUE_MASK b93 STENCIL_WRITEMASK b98 STENCIL_BACK_FUNC 8800 '
      + 'STENCIL_BACK_FAIL 8801 STENCIL_BACK_PASS_DEPTH_FAIL 8802 STENCIL_BACK_PASS_DEPTH_PASS 8803 STENCIL_BACK_REF 8ca3 '
      + 'STENCIL_BACK_VALUE_MASK 8ca4 STENCIL_BACK_WRITEMASK 8ca5 VIEWPORT ba2 SCISSOR_BOX c10 COLOR_CLEAR_VALUE c22 COLOR_WRITEMASK c23 '
      + 'UNPACK_ALIGNMENT cf5 PACK_ALIGNMENT d05 MAX_TEXTURE_SIZE d33 MAX_VIEWPORT_DIMS d3a SUBPIXEL_BITS d50 RED_BITS d52 GREEN_BITS d53 '
      + 'BLUE_BITS d54 ALPHA_BITS d55 DEPTH_BITS d56 STENCIL_BITS d57 POLYGON_OFFSET_UNITS 2a00 POLYGON_OFFSET_FACTOR 8038 '
      + 'TEXTURE_BINDING_2D 8069 SAMPLE_BUFFERS 80a8 SAMPLES 80a9 SAMPLE_COVERAGE_VALUE 80aa SAMPLE_COVERAGE_INVERT 80ab '
      + 'COMPRESSED_TEXTURE_FORMATS 86a3 DONT_CARE 1100 FASTEST 1101 NICEST 1102 GENERATE_MIPMAP_HINT 8192 BYTE 1400 UNSIGNED_BYTE 1401 '
      + 'SHORT 1402 UNSIGNED_SHORT 1403 INT 1404 UNSIGNED_INT 1405 FLOAT 1406 DEPTH_COMPONENT 1902 ALPHA 1906 RGB 1907 RGBA 1908 '
      + 'LUMINANCE 1909 LUMINANCE_ALPHA 190a UNSIGNED_SHORT_4_4_4_4 8033 UNSIGNED_SHORT_5_5_5_1 8034 UNSIGNED_SHORT_5_6_5 8363 '
      + 'FRAGMENT_SHADER 8b30 VERTEX_SHADER 8b31 MAX_VERTEX_ATTRIBS 8869 MAX_VERTEX_UNIFORM_VECTORS 8dfb MAX_VARYING_VECTORS 8dfc '
      + 'MAX_COMBINED_TEXTURE_IMAGE_UNITS 8b4d MAX_VERTEX_TEXTURE_IMAGE_UNITS 8b4c MAX_TEXTURE_IMAGE_UNITS 8872 '
      + 'MAX_FRAGMENT_UNIFORM_VECTORS 8dfd SHADER_TYPE 8b4f DELETE_STATUS 8b80 LINK_STATUS 8b82 VALIDATE_STATUS 8b83 ATTACHED_SHADERS 8b85 '
      + 'ACTIVE_UNIFORMS 8b86 ACTIVE_ATTRIBUTES 8b89 SHADING_LANGUAGE_VERSION 8b8c CURRENT_PROGRAM 8b8d NEVER 200 LESS 201 EQUAL 202 '
      + 'LEQUAL 203 GREATER 204 NOTEQUAL 205 GEQUAL 206 ALWAYS 207 KEEP 1e00 REPLACE 1e01 INCR 1e02 DECR 1e03 INVERT 150a INCR_WRAP 8507 '
      + 'DECR_WRAP 8508 VENDOR 1f00 RENDERER 1f01 VERSION 1f02 NEAREST 2600 LINEAR 2601 NEAREST_MIPMAP_NEAREST 2700 '
      + 'LINEAR_MIPMAP_NEAREST 2701 NEAREST_MIPMAP_LINEAR 2702 LINEAR_MIPMAP_LINEAR 2703 TEXTURE_MAG_FILTER 2800 TEXTURE_MIN_FILTER 2801 '
      + 'TEXTURE_WRAP_S 2802 TEXTURE_WRAP_T 2803 TEXTURE_2D de1 TEXTURE 1702 TEXTURE_CUBE_MAP 8513 TEXTURE_BINDING_CUBE_MAP 8514 '
      + 'TEXTURE_CUBE_MAP_POSITIVE_X 8515 TEXTURE_CUBE_MAP_NEGATIVE_X 8516 TEXTURE_CUBE_MAP_POSITIVE_Y 8517 TEXTURE_CUBE_MAP_NEGATIVE_Y 8518 '
      + 'TEXTURE_CUBE_MAP_POSITIVE_Z 8519 TEXTURE_CUBE_MAP_NEGATIVE_Z 851a MAX_CUBE_MAP_TEXTURE_SIZE 851c ACTIVE_TEXTURE 84e0 REPEAT 2901 '
      + 'CLAMP_TO_EDGE 812f MIRRORED_REPEAT 8370 FLOAT_VEC2 8b50 FLOAT_VEC3 8b51 FLOAT_VEC4 8b52 INT_VEC2 8b53 INT_VEC3 8b54 INT_VEC4 8b55 '
      + 'BOOL 8b56 BOOL_VEC2 8b57 BOOL_VEC3 8b58 BOOL_VEC4 8b59 FLOAT_MAT2 8b5a FLOAT_MAT3 8b5b FLOAT_MAT4 8b5c SAMPLER_2D 8b5e '
      + 'SAMPLER_CUBE 8b60 VERTEX_ATTRIB_ARRAY_ENABLED 8622 VERTEX_ATTRIB_ARRAY_SIZE 8623 VERTEX_ATTRIB_ARRAY_STRIDE 8624 '
      + 'VERTEX_ATTRIB_ARRAY_TYPE 8625 VERTEX_ATTRIB_ARRAY_NORMALIZED 886a VERTEX_ATTRIB_ARRAY_POINTER 8645 '
      + 'VERTEX_ATTRIB_ARRAY_BUFFER_BINDING 889f IMPLEMENTATION_COLOR_READ_TYPE 8b9a IMPLEMENTATION_COLOR_READ_FORMAT 8b9b '
      + 'COMPILE_STATUS 8b81 LOW_FLOAT 8df0 MEDIUM_FLOAT 8df1 HIGH_FLOAT 8df2 LOW_INT 8df3 MEDIUM_INT 8df4 HIGH_INT 8df5 FRAMEBUFFER 8d40 '
      + 'RENDERBUFFER 8d41 RGBA4 8056 RGB5_A1 8057 RGB565 8d62 DEPTH_COMPONENT16 81a5 STENCIL_INDEX8 8d48 DEPTH_STENCIL 84f9 '
      + 'RENDERBUFFER_WIDTH 8d42 RENDERBUFFER_HEIGHT 8d43 RENDERBUFFER_INTERNAL_FORMAT 8d44 RENDERBUFFER_RED_SIZE 8d50 '
      + 'RENDERBUFFER_GREEN_SIZE 8d51 RENDERBUFFER_BLUE_SIZE 8d52 RENDERBUFFER_ALPHA_SIZE 8d53 RENDERBUFFER_DEPTH_SIZE 8d54 '
      + 'RENDERBUFFER_STENCIL_SIZE 8d55 FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE 8cd0 FRAMEBUFFER_ATTACHMENT_OBJECT_NAME 8cd1 '
      + 'FRAMEBUFFER_ATTACHMENT_TEXTURE_LEVEL 8cd2 FRAMEBUFFER_ATTACHMENT_TEXTURE_CUBE_MAP_FACE 8cd3 COLOR_ATTACHMENT0 8ce0 '
      + 'DEPTH_ATTACHMENT 8d00 STENCIL_ATTACHMENT 8d20 DEPTH_STENCIL_ATTACHMENT 821a NONE 0 FRAMEBUFFER_COMPLETE 8cd5 '
      + 'FRAMEBUFFER_INCOMPLETE_ATTACHMENT 8cd6 FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT 8cd7 FRAMEBUFFER_INCOMPLETE_DIMENSIONS 8cd9 '
      + 'FRAMEBUFFER_UNSUPPORTED 8cdd FRAMEBUFFER_BINDING 8ca6 RENDERBUFFER_BINDING 8ca7 MAX_RENDERBUFFER_SIZE 84e8 '
      + 'INVALID_FRAMEBUFFER_OPERATION 506 UNPACK_FLIP_Y_WEBGL 9240 UNPACK_PREMULTIPLY_ALPHA_WEBGL 9241 CONTEXT_LOST_WEBGL 9242 '
      + 'UNPACK_COLORSPACE_CONVERSION_WEBGL 9243 BROWSER_DEFAULT_WEBGL 9244';
    const words = list.split(' ');
    for (let i = 0; i < 32; i++) listAdd(words, `TEXTURE${i}`, (0x84c0 + i).toString(16));
    for (let i = 0; i < words.length; i += 2) {
      const value = parseInt(words[i + 1], 16);
      for (const target of each([WebGLRenderingContext, WebGLRenderingContext.prototype])) {
        defineProperty(target, words[i], { value, enumerable: true });
      }
    }

    const interfaces = {
      WebGLRenderingContext, WebGLObject, WebGLUniformLocation, WebGLContextEvent,
      WebGLActiveInfo: infoOf({}).constructor, WebGLShaderPrecisionFormat: precisionOf({}).constructor,
    };
    for (const kind of each(kinds)) interfaces[kind.name] = kind;
    return {
      interfaces,
      // What `contexts` in prelude_canvas.js keeps of such a context, or null if there is none to be had.
      open(canvas, options) {
        const on = (name, otherwise) => { const v = options?.[name]; return v === undefined ? otherwise : !!v; };
        const attributes = {
          alpha: on('alpha', true), antialias: false, depth: on('depth', true), desynchronized: false,
          failIfMajorPerformanceCaveat: false, powerPreference: 'default', premultipliedAlpha: on('premultipliedAlpha', true),
          preserveDrawingBuffer: on('preserveDrawingBuffer', false), stencil: on('stencil', false),
        };
        const s = { id: 0, canvas, attributes, lost: false, restorable: false, life: 0, size: [0, 0], objects: [], extensions: null, unpack: [0, 0] };
        const context = new WebGLRenderingContext(only, s);
        const { width, height } = canvas;
        s.id = lent.canvasOpen(context, canvas, width, height);
        if (s.id === 0) return null;
        if (!open(s, width, height)) return null;
        return {
          id: s.id,
          context,
          // Brings what was drawn to where the canvas is read.
          present: () => show(s),
          resized(w, h) {
            const got = run(s, C.resize, null, w, h);
            if (got !== null) s.size = got;
            if (!s.lost) {
              drawn.add(s);
              lent.glPending();
            }
          },
        };
      },
      flush() { for (const s of each(drawn)) show(s); },
    };
  };
  let webglParts;
  const webgl = () => webglParts ??= makeWebGL();
