  // ===== prelude_webgl.js: WebGL 1 and 2 =====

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
      + 'vertexAttribPointer viewport getAttachedShaders '
      + 'extend texImage3D texSubImage3D texStorage compressedTexImage compressedTexSubImage copyTexSubImage3D '
      + 'copyBufferSubData getBufferSubData vertexAttribDivisor bindVertexArray bindSampler samplerParameter '
      + 'getSamplerParameter beginQuery endQuery getQuery getQueryParameter clientWaitSync getSyncParameter '
      + 'bindTransformFeedback beginTransformFeedback endTransformFeedback pauseTransformFeedback '
      + 'transformFeedbackVaryings getTransformFeedbackVarying bindBufferRange getIndexedParameter '
      + 'getUniformBlockIndex getUniformIndices getActiveUniforms getActiveUniformBlockParameter '
      + 'getActiveUniformBlockName uniformBlockBinding getFragDataLocation framebufferTextureLayer drawBuffers '
      + 'readBuffer blitFramebuffer clearBuffer getInternalformatParameter contextInfo isContextLost retained').split(' '), (name, i) => { C[name] = i; });
    // And those of its extensions.
    const E = create(null);
    listEach(('OES_standard_derivatives OES_element_index_uint OES_vertex_array_object ANGLE_instanced_arrays '
      + 'OES_texture_float OES_texture_float_linear OES_texture_half_float OES_texture_half_float_linear '
      + 'WEBGL_depth_texture WEBGL_draw_buffers EXT_blend_minmax EXT_frag_depth EXT_shader_texture_lod '
      + 'EXT_texture_filter_anisotropic EXT_color_buffer_float EXT_color_buffer_half_float WEBGL_color_buffer_float '
      + 'EXT_float_blend WEBGL_compressed_texture_s3tc WEBGL_compressed_texture_s3tc_srgb WEBGL_compressed_texture_etc '
      + 'WEBGL_compressed_texture_astc EXT_texture_compression_bptc EXT_texture_compression_rgtc WEBGL_lose_context'
    ).split(' '), (name, i) => { E[name] = i; });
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
    const kinds = listMap(['WebGLBuffer', 'WebGLTexture', 'WebGLRenderbuffer', 'WebGLFramebuffer', 'WebGLShader', 'WebGLProgram',
      'WebGLVertexArrayObject', 'WebGLSampler', 'WebGLQuery', 'WebGLSync', 'WebGLTransformFeedback'], child);
    const BUFFER = 0;
    const TEXTURE = 1;
    const RENDER = 2;
    const FRAME = 3;
    const SHADER = 4;
    const PROGRAM = 5;
    const ARRAY = 6;
    const SAMPLER = 7;
    const QUERY = 8;
    const SYNC = 9;
    const FEEDBACK = 10;
    // Those can be in use when they are deleted.
    const stays = (kind) => kind === SHADER || kind === PROGRAM;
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
    const restore = (s) => {
      if (s.restoring) return;
      s.restoring = true;
      native.task(() => {
        s.restoring = false;
        // Opening again goes through the same site and crash limits as creation.
        if (!s.restorable) return void lent.gl(s.id, C.fail, null, INVALID_OPERATION);
        if (!open(s, s.canvas.width, s.canvas.height)) return;
        s.restorable = false;
        dispatch(s.canvas, new WebGLContextEvent('webglcontextrestored'), true);
      });
    };
    const lose = (s, simulated) => {
      if (s.lost) return;
      s.lost = true;
      s.size = [0, 0];
      s.restorable = false;
      s.simulated = simulated;
      s.deleted.clear();
      listEach(s.objects, (objects) => objects.clear());
      drawn.delete(s);
      native.task(() => {
        const event = new WebGLContextEvent('webglcontextlost', { cancelable: true });
        s.restorable = !dispatch(s.canvas, event, true);
        if (s.restorable && !simulated) restore(s);
      });
    };
    const resizeFailed = (s) => {
      // Discard the old objects and replace any allocation error with context loss.
      run(s, C.lose, null);
      lose(s, false);
    };
    const show = (s) => {
      if (!drawn.delete(s) || lent.glShow(s.id)) return;
      if (run(s, C.isContextLost, null) !== false) return lose(s, false);
      // One more chance after other tasks can release picture memory.
      if (s.retry) return;
      s.retry = true;
      const life = s.life;
      native.task(() => {
        if (life !== s.life || s.lost) return;
        s.retry = false;
        if (!drawn.has(s) && !lent.glShow(s.id) && run(s, C.isContextLost, null) !== false) lose(s, false);
      });
    };
    // Whether pictures are flipped and multiplied, the length and the number of rows, and what is left out before: pixels, rows, pictures.
    const newUnpack = () => ({ flip: 0, multiply: 0, row: 0, rows: 0, x: 0, y: 0, z: 0 });
    const open = (s, width, height) => {
      const a = s.attributes;
      const size = lent.glOpen(s.id, width, height, a.alpha, a.depth, a.stencil, a.premultipliedAlpha, a.preserveDrawingBuffer,
        a.antialias, s.two, a.failIfMajorPerformanceCaveat);
      if (size === undefined) return false;
      s.size = size;
      s.lost = false;
      s.retry = false;
      s.life++;
      s.info = null;
      s.objects = listMap(kinds, () => new Map());
      s.created = listMap(kinds, () => 0);
      s.deleted = new Set();
      s.scheduled = false;
      s.extensions = create(null);
      s.unpack = newUnpack();
      s.pack = [0, 0, 0];
      // An empty one is seen, too.
      drawn.add(s);
      lent.glPending();
      return true;
    };
    // Sample buffers can change on resize. The other flags describe the Metal device.
    const info = (s) => {
      if (s.info === null) {
        s.info = run(s, C.contextInfo, null);
        if (s.info === null) lose(s, false);
      }
      return s.info;
    };

    // The number of an object for the host: 0 for null, -1 for one that it must not get.
    const idOf = (s, value, kind, needed = false) => {
      if (value === null || value === undefined) {
        if (needed) throw new TypeError(`the value is not a ${kinds[kind].name}`);
        return 0;
      }
      const o = inner.get(value);
      if (o === undefined || o.kind !== kind) throw new TypeError(`the value is not a ${kinds[kind].name}`);
      if (o.s !== s || o.life !== s.life || o.deleted && !stays(kind)) {
        fail(s, INVALID_OPERATION);
        return -1;
      }
      return o.id;
    };
    // A fence created or observed unsignaled in this task cannot change
    // status until control has returned to the event loop, even after finish.
    // A queued callback could run after another task has already polled.
    const waiting = new WeakMap();
    const unsignaled = (sync) => waiting.set(sync, lent.glTask());
    let last = 0;
    // Only the helper knows which deleted programs are still current and
    // which deleted shaders are still attached. Batch one query per task,
    // or ask sooner when creation needs a slot.
    const sweep = (s) => {
      if (!s.deleted.size || s.lost) return;
      const ids = run(s, C.retained, null);
      if (ids === null) return;
      const keep = new Set(each(ids));
      for (const o of each(s.deleted)) {
        if (keep.has(o.id)) continue;
        s.objects[o.kind].delete(o.id);
        s.deleted.delete(o);
      }
    };
    const scheduleSweep = (s) => {
      if (!s.deleted.size || s.scheduled || s.lost) return;
      s.scheduled = true;
      const life = s.life;
      native.task(() => {
        if (s.life !== life) return;
        s.scheduled = false;
        sweep(s);
      });
    };
    const make = (s, kind, what = 0) => {
      if (s.lost) return null;
      // Match the live and retained name limits in lean_gpu::record, even when
      // creation is queued and script never checks getError().
      if (stays(kind) && s.objects[kind].size >= 1024) sweep(s);
      if (last >= 0xffffffff || s.objects[kind].size >= (stays(kind) ? 1024 : 65536)
        || (stays(kind) && s.created[kind] >= 1 << 20)) return fail(s, 0x505), null;
      const made = new kinds[kind](only);
      const id = ++last;
      inner.set(made, { s, life: s.life, kind, id, deleted: false });
      run(s, C.create, null, kind, id, what);
      s.objects[kind].set(id, made);
      s.created[kind]++;
      return made;
    };
    const drop = (s, kind, value) => {
      if (value === null || value === undefined || s.lost) return;
      const o = inner.get(value);
      if (o === undefined || o.kind !== kind) throw new TypeError(`the value is not a ${kinds[kind].name}`);
      if (o.s !== s || o.life !== s.life) return fail(s, INVALID_OPERATION);
      if (o.deleted) return;
      o.deleted = true;
      run(s, C.remove, null, kind, o.id);
      // Those that are in use can still be asked for.
      if (!stays(kind)) s.objects[kind].delete(o.id);
      else {
        s.deleted.add(o);
        scheduleSweep(s);
      }
    };
    const is = (s, kind, value) => {
      const o = value === null || value === undefined ? undefined : inner.get(value);
      return o !== undefined && o.kind === kind && o.s === s && o.life === s.life && !o.deleted && run(s, C.is, null, kind, o.id) === true;
    };
    const objectOf = (s, kind, id) => s.objects[kind].get(id) ?? null;

    // ----- numbers and lists -----

    const isBytes = (v) => ArrayBuffer.isView(v) || v instanceof ArrayBuffer;
    const size = (v) => { v = Math.trunc(Number(v)); return Number.isFinite(v) ? v : 0; };
    // The part of an array from an item on, so many or all of them. Undefined if there are not so many.
    const part = (s, v, offset = 0, count = 0) => {
      offset = size(offset);
      count = size(count);
      if (offset === 0 && count === 0) return v;
      const width = v.BYTES_PER_ELEMENT ?? 1;
      const all = v.byteLength / width;
      if (offset < 0 || count < 0 || offset > all || count > all - offset) return fail(s, INVALID_VALUE);
      return new Uint8Array(v.buffer, v.byteOffset + offset * width, (count === 0 ? all - offset : count) * width);
    };
    const floatsOf = (v) => (v instanceof Float32Array ? v : new Float32Array(v));
    const intsOf = (v) => (v instanceof Int32Array ? v : new Int32Array(v));
    const unsignedOf = (v) => (v instanceof Uint32Array ? v : new Uint32Array(v));
    // `kind` is 0 for floats, 1 for whole numbers and 2 for those without a sign.
    const uniform = (s, location, kind, cols, rows, data, ...numbers) => {
      if (location === null || location === undefined || s.lost) return;
      const at = inner.get(location);
      if (at?.serial === undefined) throw new TypeError('the value is not a WebGLUniformLocation');
      if (at.s !== s || at.life !== s.life) return fail(s, INVALID_OPERATION);
      lent.gl(s.id, C.uniform, data, at.serial, at.at, kind, cols, rows, ...each(numbers));
    };
    const uniformList = (context, location, kind, rows, v, offset, count) => {
      const s = stateOf(context);
      v = part(s, v, offset, count);
      if (v !== undefined) uniform(s, location, kind, 1, rows, v);
    };
    const matrix = (context, location, transpose, value, cols, rows, offset, count) => {
      const s = stateOf(context);
      value = floatsOf(value);
      if (transpose && !s.two) return fail(s, INVALID_VALUE);
      const list = part(s, value, offset, count);
      if (list === undefined) return;
      if (!transpose) return uniform(s, location, 0, cols, rows, list);
      const from = new Float32Array(list.buffer, list.byteOffset, list.byteLength / 4);
      const to = new Float32Array(from.length);
      const all = cols * rows;
      for (let i = 0; i < to.length; i++) {
        const at = i % all;
        to[i] = from[i - at + (at % rows) * cols + Math.floor(at / rows)];
      }
      uniform(s, location, 0, cols, rows, to);
    };
    const attribute = (context, index, v, kind = 0) => {
      const s = stateOf(context);
      run(s, C.vertexAttrib, null, index >>> 0, v[0], v[1] ?? 0, v[2] ?? 0, v[3] ?? 1, kind);
    };
    const attributeList = (context, index, v, count) => {
      v = floatsOf(v);
      if (v.length < count) return fail(stateOf(context), INVALID_VALUE);
      attribute(context, index, v.subarray(0, count));
    };

    // ----- pictures -----

    // Whether an array is of the kind that a type of pixels needs.
    const suits = (type, v) => {
      switch (type) {
        case 0x1401: return v instanceof Uint8Array || v instanceof Uint8ClampedArray;
        case 0x1400: return v instanceof Int8Array;
        case 0x1402: return v instanceof Int16Array;
        case 0x1404: return v instanceof Int32Array;
        case 0x1406: return v instanceof Float32Array;
        case 0x1403: case 0x8033: case 0x8034: case 0x8363: case 0x140b: case 0x8d61: return v instanceof Uint16Array;
        case 0x1405: case 0x84fa: case 0x8368: case 0x8c3b: case 0x8c3e: return v instanceof Uint32Array;
        // These are in pairs, which no array has.
        case 0x8dad: return false;
        default: return true;
      }
    };
    // `{ width, height, data }` of something that script draws with, or null if it is not there. Its colors are not
    // multiplied by alpha.
    const pictureOf = (source) => {
      if (source instanceof the('ImageData')) return source;
      return canvas2d().pixelsOf(source);
    };
    // Flipping and multiplying do not apply to an `ImageBitmap`, which was made as it should be.
    const asItIs = (s, source, f) => {
      const { flip, multiply } = s.unpack;
      const bitmap = source instanceof canvas2d().ImageBitmap && (flip || multiply);
      const set = (a, b) => {
        run(s, C.pixelStorei, null, 0x9240, a);
        run(s, C.pixelStorei, null, 0x9241, b);
      };
      if (bitmap) set(0, 0);
      f();
      if (bitmap) set(flip, multiply);
    };
    // The bytes of a part of a picture, whose layers are one below the other. Undefined if it does not have that.
    const cutOf = (s, picture, width, height, depth) => {
      const { rows, x, y, z } = s.unpack;
      if (depth === 1 && !x && !y && !z && width === picture.width && height === picture.height) return picture.data;
      const step = rows || height;
      if (width < 0 || height < 0 || depth < 0 || height > step || x + width > picture.width
        || (z + depth - 1) * step + y + height > picture.height) return undefined;
      const line = width * 4;
      const out = new Uint8Array(line * height * depth);
      const { data } = picture;
      for (let layer = 0; layer < depth; layer++) {
        for (let row = 0; row < height; row++) {
          const from = (((z + layer) * step + y + row) * picture.width + x) * 4;
          out.set(data.subarray(from, from + line), (layer * height + row) * line);
        }
      }
      return out;
    };
    // Calls that take pixels. `numbers` are all that come before the place of the pixels, `area` is their size.
    const upload = (s, code, numbers, type, area, source, offset, needed) => {
      if (source === null || source === undefined) {
        if (needed) return fail(s, INVALID_VALUE);
        return void run(s, code, null, ...each(numbers), 0);
      }
      if (ArrayBuffer.isView(source)) {
        if (!suits(type, source)) return fail(s, INVALID_OPERATION);
        source = part(s, source, offset);
        if (source !== undefined) run(s, code, source, ...each(numbers), 0);
        return;
      }
      if (!s.two) throw new TypeError('the pixels are not an array');
      // From a buffer.
      if (typeof source !== 'object') return void run(s, code, null, ...each(numbers), 2, size(source));
      const picture = pictureOf(source);
      const data = picture === null ? undefined : cutOf(s, picture, ...each(area));
      if (data === undefined) return fail(s, picture === null ? INVALID_VALUE : INVALID_OPERATION);
      asItIs(s, source, () => { run(s, code, data, ...each(numbers), 1); });
    };
    // Those with formats of blocks. In the older version, and with an array, `source` is that; otherwise it is the length of what is in a buffer.
    const uploadBlocks = (s, code, numbers, deep, source, offset, count) => {
      if (ArrayBuffer.isView(source)) {
        source = part(s, source, offset, count);
        if (source !== undefined) run(s, code, source, ...each(numbers), 0, 0, deep);
        return;
      }
      if (!s.two || source === null || source === undefined) throw new TypeError('the data is not an array');
      run(s, code, null, ...each(numbers), 2, size(offset), deep);
    };

    // ----- extensions -----

    // `{ NAME: value }` from pairs, with numbers to the base of 16.
    const constants = (text) => {
      const words = text.split(' ');
      const out = {};
      for (let i = 0; i < words.length; i += 2) out[words[i]] = parseInt(words[i + 1], 16);
      return out;
    };
    const numbered = (from, to, name, first) => {
      let out = '';
      for (let i = from; i < to; i++) out += ` ${name(i)} ${(first + i).toString(16)}`;
      return out;
    };
    const component = 'FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE_EXT 8211 UNSIGNED_NORMALIZED_EXT 8c17';
    const nothing = () => ({});
    const ASTC = '4x4 5x4 5x5 6x5 6x6 8x5 8x6 8x8 10x5 10x6 10x8 10x10 12x10 12x12'.split(' ');
    // What each has besides its numbers. The first list is for both versions, the second for the older one, as the other has all of it.
    const extensions = {
      EXT_color_buffer_half_float: () => constants(`RGBA16F_EXT 881a RGB16F_EXT 881b ${component}`),
      EXT_float_blend: nothing,
      EXT_texture_compression_bptc: () => constants('COMPRESSED_RGBA_BPTC_UNORM_EXT 8e8c COMPRESSED_SRGB_ALPHA_BPTC_UNORM_EXT 8e8d '
        + 'COMPRESSED_RGB_BPTC_SIGNED_FLOAT_EXT 8e8e COMPRESSED_RGB_BPTC_UNSIGNED_FLOAT_EXT 8e8f'),
      EXT_texture_compression_rgtc: () => constants('COMPRESSED_RED_RGTC1_EXT 8dbb COMPRESSED_SIGNED_RED_RGTC1_EXT 8dbc '
        + 'COMPRESSED_RED_GREEN_RGTC2_EXT 8dbd COMPRESSED_SIGNED_RED_GREEN_RGTC2_EXT 8dbe'),
      EXT_texture_filter_anisotropic: () => constants('TEXTURE_MAX_ANISOTROPY_EXT 84fe MAX_TEXTURE_MAX_ANISOTROPY_EXT 84ff'),
      OES_texture_float_linear: nothing,
      WEBGL_compressed_texture_astc: () => ({
        ...constants(`COMPRESSED_RGBA_ASTC_4x4_KHR 93b0${numbered(1, 14, (i) => `COMPRESSED_RGBA_ASTC_${ASTC[i]}_KHR`, 0x93b0)}${
          numbered(0, 14, (i) => `COMPRESSED_SRGB8_ALPHA8_ASTC_${ASTC[i]}_KHR`, 0x93d0)}`),
        getSupportedProfiles: () => ['ldr'],
      }),
      WEBGL_compressed_texture_etc: () => constants('COMPRESSED_R11_EAC 9270 COMPRESSED_SIGNED_R11_EAC 9271 COMPRESSED_RG11_EAC 9272 '
        + 'COMPRESSED_SIGNED_RG11_EAC 9273 COMPRESSED_RGB8_ETC2 9274 COMPRESSED_SRGB8_ETC2 9275 '
        + 'COMPRESSED_RGB8_PUNCHTHROUGH_ALPHA1_ETC2 9276 COMPRESSED_SRGB8_PUNCHTHROUGH_ALPHA1_ETC2 9277 '
        + 'COMPRESSED_RGBA8_ETC2_EAC 9278 COMPRESSED_SRGB8_ALPHA8_ETC2_EAC 9279'),
      WEBGL_compressed_texture_s3tc: () => constants('COMPRESSED_RGB_S3TC_DXT1_EXT 83f0 COMPRESSED_RGBA_S3TC_DXT1_EXT 83f1 '
        + 'COMPRESSED_RGBA_S3TC_DXT3_EXT 83f2 COMPRESSED_RGBA_S3TC_DXT5_EXT 83f3'),
      WEBGL_compressed_texture_s3tc_srgb: () => constants('COMPRESSED_SRGB_S3TC_DXT1_EXT 8c4c COMPRESSED_SRGB_ALPHA_S3TC_DXT1_EXT 8c4d '
        + 'COMPRESSED_SRGB_ALPHA_S3TC_DXT3_EXT 8c4e COMPRESSED_SRGB_ALPHA_S3TC_DXT5_EXT 8c4f'),
      WEBGL_debug_renderer_info: () => constants('UNMASKED_VENDOR_WEBGL 9245 UNMASKED_RENDERER_WEBGL 9246'),
      WEBGL_lose_context: (s) => ({
        loseContext() {
          if (s.lost) return void lent.gl(s.id, C.fail, null, INVALID_OPERATION);
          run(s, C.lose, null);
          lose(s, true);
        },
        restoreContext() {
          if (!s.lost || !s.simulated || !s.restorable) return void lent.gl(s.id, C.fail, null, INVALID_OPERATION);
          restore(s);
        },
      }),
    };
    const newer = { EXT_color_buffer_float: nothing, ...extensions };
    const older = {
      ANGLE_instanced_arrays: (s) => ({
        VERTEX_ATTRIB_ARRAY_DIVISOR_ANGLE: 0x88fe,
        drawArraysInstancedANGLE(mode, first, count, instances) { arrays(s, mode, first, count, instances); },
        drawElementsInstancedANGLE(mode, count, type, offset, instances) { elements(s, mode, count, type, offset, instances); },
        vertexAttribDivisorANGLE(index, every) { run(s, C.vertexAttribDivisor, null, index >>> 0, every >>> 0); },
      }),
      EXT_blend_minmax: () => ({ MIN_EXT: 0x8007, MAX_EXT: 0x8008 }),
      EXT_frag_depth: nothing,
      EXT_shader_texture_lod: nothing,
      OES_element_index_uint: nothing,
      OES_standard_derivatives: () => ({ FRAGMENT_SHADER_DERIVATIVE_HINT_OES: 0x8b8b }),
      OES_texture_float: nothing,
      OES_texture_half_float: () => ({ HALF_FLOAT_OES: 0x8d61 }),
      OES_texture_half_float_linear: nothing,
      OES_vertex_array_object: (s) => ({
        VERTEX_ARRAY_BINDING_OES: 0x85b5,
        createVertexArrayOES: () => make(s, ARRAY),
        deleteVertexArrayOES(array) { drop(s, ARRAY, array); },
        isVertexArrayOES: (array) => is(s, ARRAY, array),
        bindVertexArrayOES(array) { bindArray(s, array); },
      }),
      WEBGL_color_buffer_float: () => constants(`RGBA32F_EXT 8814 RGB32F_EXT 8815 ${component}`),
      WEBGL_depth_texture: () => ({ UNSIGNED_INT_24_8_WEBGL: 0x84fa }),
      WEBGL_draw_buffers: (s) => ({
        ...constants(`MAX_COLOR_ATTACHMENTS_WEBGL 8cdf MAX_DRAW_BUFFERS_WEBGL 8824${
          numbered(0, 16, (i) => `COLOR_ATTACHMENT${i}_WEBGL`, 0x8ce0)}${numbered(0, 16, (i) => `DRAW_BUFFER${i}_WEBGL`, 0x8825)}`),
        drawBuffersWEBGL(list) { run(s, C.drawBuffers, null, ...each(listMap([...each(pageSequence(list))], (v) => v >>> 0))); },
      }),
      ...extensions,
    };
    // Floats that one can have as textures one can draw on, too, as pages have come to expect.
    const together = {
      __proto__: null, OES_texture_float: ['WEBGL_color_buffer_float', 'EXT_float_blend'], OES_texture_half_float: ['EXT_color_buffer_half_float'],
      EXT_color_buffer_float: ['EXT_float_blend'], WEBGL_color_buffer_float: ['EXT_float_blend'],
    };
    const known = (s) => (s.two ? newer : older);
    const supported = (s, key) => {
      switch (key) {
        case 'OES_texture_float_linear': return info(s)?.[1] === 1;
        case 'WEBGL_compressed_texture_s3tc':
        case 'WEBGL_compressed_texture_s3tc_srgb':
        case 'EXT_texture_compression_bptc':
        case 'EXT_texture_compression_rgtc': return info(s)?.[2] === 1;
        default: return true;
      }
    };
    // The formats of blocks that extensions bring, from the first to the last.
    const blocks = [
      ['WEBGL_compressed_texture_s3tc', 0x83f0, 0x83f3], ['WEBGL_compressed_texture_s3tc_srgb', 0x8c4c, 0x8c4f],
      ['WEBGL_compressed_texture_etc', 0x9270, 0x9279], ['WEBGL_compressed_texture_astc', 0x93b0, 0x93bd],
      ['WEBGL_compressed_texture_astc', 0x93d0, 0x93dd], ['EXT_texture_compression_bptc', 0x8e8c, 0x8e8f],
      ['EXT_texture_compression_rgtc', 0x8dbb, 0x8dbe],
    ];
    const blockFormats = (s) => {
      const out = [];
      listEach(blocks, ({ 0: name, 1: from, 2: to }) => {
        if (s.extensions[name]) for (let i = from; i <= to; i++) listPush(out, i);
      });
      return out;
    };

    // ----- what both versions do, one of them with an extension -----

    const arrays = (s, mode, first, count, instances) => {
      paint(s, C.drawArrays, mode >>> 0, first | 0, count | 0, instances | 0);
    };
    const elements = (s, mode, count, type, offset, instances) => {
      type >>>= 0;
      if (type === 0x1405 && !s.two && !s.extensions.OES_element_index_uint) return fail(s, INVALID_ENUM);
      paint(s, C.drawElements, mode >>> 0, count | 0, type, size(offset), instances | 0);
    };
    const bindArray = (s, array) => {
      const id = idOf(s, array, ARRAY);
      if (id >= 0) run(s, C.bindVertexArray, null, id);
    };

    // ----- getParameter -----

    const texts = { __proto__: null, 0x1f00: 'Leanium', 0x1f01: 'Leanium WebGL', 0x1f02: 'WebGL 1.0', 0x8b8c: 'WebGL GLSL ES 1.0' };
    const textsOfTwo = { __proto__: null, 0x1f02: 'WebGL 2.0', 0x8b8c: 'WebGL GLSL ES 3.00' };
    const named = {
      __proto__: null, 0x8b8d: PROGRAM, 0x8894: BUFFER, 0x8895: BUFFER, 0x8069: TEXTURE, 0x8514: TEXTURE, 0x8ca6: FRAME, 0x8ca7: RENDER,
      0x85b5: ARRAY, 0x8919: SAMPLER, 0x8c1d: TEXTURE, 0x806a: TEXTURE, 0x8caa: FRAME, 0x8f36: BUFFER, 0x8f37: BUFFER, 0x88ed: BUFFER,
      0x88ef: BUFFER, 0x8c8f: BUFFER, 0x8a28: BUFFER, 0x8e25: FEEDBACK,
    };
    const listed = {
      __proto__: null, 0x846d: Float32Array, 0x846e: Float32Array, 0x8005: Float32Array, 0xc22: Float32Array, 0xb70: Float32Array,
      0xba2: Int32Array, 0xc10: Int32Array, 0xd3a: Int32Array,
    };

    const unpackKeys = { __proto__: null, 0x9240: 'flip', 0x9241: 'multiply', 0xcf2: 'row', 0x806e: 'rows', 0xcf4: 'x', 0xcf3: 'y', 0x806d: 'z' };
    const packKeys = { __proto__: null, 0xd02: 0, 0xd04: 1, 0xd03: 2 };
    const listOfKind = [Float32Array, Int32Array, Uint32Array];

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
        return s.lost || !info(s) ? null : { ...s.attributes, antialias: s.info[0] === 1 };
      }
      isContextLost() {
        const s = stateOf(this);
        if (!s.lost && run(s, C.isContextLost, null)) lose(s, false);
        return s.lost;
      }
      getSupportedExtensions() {
        const s = stateOf(this);
        if (s.lost || !info(s)) return null;
        return listSort(listFilter(Object.keys(known(s)), (key) => supported(s, key)));
      }
      getExtension(name) {
        const s = stateOf(this);
        name = `${name}`.toLowerCase();
        const all = known(s);
        const key = listFind(Object.keys(all), (k) => k.toLowerCase() === name);
        if (key === undefined || s.lost || !supported(s, key)) return null;
        if (s.extensions[key]) return s.extensions[key];
        if (E[key] !== undefined) run(s, C.extend, null, E[key]);
        listEach(together[key] ?? [], (other) => { run(s, C.extend, null, E[other]); });
        return s.extensions[key] = all[key](s);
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
        if (target >>> 0 === 0x8b8b && !s.two && !s.extensions.OES_standard_derivatives) return fail(s, INVALID_ENUM);
        run(s, C.hint, null, target >>> 0, mode >>> 0);
      }
      lineWidth(width) { run(stateOf(this), C.lineWidth, null, width); }
      pixelStorei(name, value) {
        const s = stateOf(this);
        name >>>= 0;
        value |= 0;
        const key = unpackKeys[name];
        const own = packKeys[name];
        if (key !== undefined && value >= 0) s.unpack[key] = value;
        if (own !== undefined && value >= 0) s.pack[own] = value;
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
        if (s.two && name in textsOfTwo) return textsOfTwo[name];
        if (name in texts) return texts[name];
        if (name === 0x9245 || name === 0x9246) {
          if (!s.extensions.WEBGL_debug_renderer_info) return fail(s, INVALID_ENUM), null;
          // The only backend. Keep the exact device model private.
          return name === 0x9245 ? 'Apple Inc.' : 'Apple GPU (Metal)';
        }
        if (name === 0x86a3) return new Uint32Array(blockFormats(s)); // COMPRESSED_TEXTURE_FORMATS
        if (name === 0x8b8b && !s.two && !s.extensions.OES_standard_derivatives) return fail(s, INVALID_ENUM), null;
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
      bufferData(target, data, usage, offset, count) {
        const s = stateOf(this);
        if (s.two && ArrayBuffer.isView(data)) data = part(s, data, offset, count);
        if (data === undefined) return;
        if (isBytes(data)) run(s, C.bufferData, data, target >>> 0, usage >>> 0, 0);
        else if (data === null) fail(s, INVALID_VALUE);
        else run(s, C.bufferData, null, target >>> 0, usage >>> 0, size(data));
      }
      bufferSubData(target, offset, data, from, count) {
        const s = stateOf(this);
        if (!isBytes(data)) throw new TypeError('the data is not a buffer');
        if (s.two && ArrayBuffer.isView(data)) data = part(s, data, from, count);
        if (data !== undefined) run(s, C.bufferSubData, data, target >>> 0, size(offset));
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
        name >>>= 0;
        if (name === 0x889f) return objectOf(s, BUFFER, value);
        // The kind of the numbers comes first.
        return name === 0x8626 ? new (listOfKind[value[0]])(listSlice(value, 1)) : value;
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
        if (id > 0) run(s, C.compileShader, null, id);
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
        if (a > 0 && b > 0) {
          run(s, C.detachShader, null, a, b);
          scheduleSweep(s);
        }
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
        if (id >= 0) {
          run(s, C.useProgram, null, id);
          scheduleSweep(s);
        }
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
        if (type >= 0x8dc6 && type <= 0x8dc8) return new Uint32Array(values);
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
      uniform1fv(location, v, from, count) { uniformList(this, location, 0, 1, floatsOf(v), from, count); }
      uniform2fv(location, v, from, count) { uniformList(this, location, 0, 2, floatsOf(v), from, count); }
      uniform3fv(location, v, from, count) { uniformList(this, location, 0, 3, floatsOf(v), from, count); }
      uniform4fv(location, v, from, count) { uniformList(this, location, 0, 4, floatsOf(v), from, count); }
      uniform1iv(location, v, from, count) { uniformList(this, location, 1, 1, intsOf(v), from, count); }
      uniform2iv(location, v, from, count) { uniformList(this, location, 1, 2, intsOf(v), from, count); }
      uniform3iv(location, v, from, count) { uniformList(this, location, 1, 3, intsOf(v), from, count); }
      uniform4iv(location, v, from, count) { uniformList(this, location, 1, 4, intsOf(v), from, count); }
      uniformMatrix2fv(location, transpose, v, from, count) { matrix(this, location, transpose, v, 2, 2, from, count); }
      uniformMatrix3fv(location, transpose, v, from, count) { matrix(this, location, transpose, v, 3, 3, from, count); }
      uniformMatrix4fv(location, transpose, v, from, count) { matrix(this, location, transpose, v, 4, 4, from, count); }

      // ----- textures -----
      createTexture() { return make(stateOf(this), TEXTURE); }
      deleteTexture(texture) { drop(stateOf(this), TEXTURE, texture); }
      isTexture(texture) { return is(stateOf(this), TEXTURE, texture); }
      bindTexture(target, texture) {
        const s = stateOf(this);
        const id = idOf(s, texture, TEXTURE);
        if (id >= 0) run(s, C.bindTexture, null, target >>> 0, id);
      }
      texParameteri(target, name, value) { run(stateOf(this), C.texParameter, null, target >>> 0, name >>> 0, value | 0); }
      texParameterf(target, name, value) { run(stateOf(this), C.texParameter, null, target >>> 0, name >>> 0, value); }
      getTexParameter(target, name) { return run(stateOf(this), C.getTexParameter, null, target >>> 0, name >>> 0); }
      generateMipmap(target) { run(stateOf(this), C.generateMipmap, null, target >>> 0); }
      texImage2D(target, level, internal, ...rest) {
        const s = stateOf(this);
        target >>>= 0;
        level |= 0;
        internal |= 0;
        if (rest.length >= 6) {
          const { 0: width, 1: height, 2: border, 3: format, 4: type, 5: pixels, 6: from } = rest;
          const area = [width | 0, height | 0, 1];
          upload(s, C.texImage2D, [target, level, internal, area[0], area[1], border | 0, format >>> 0, type >>> 0], type >>> 0, area, pixels, from, false);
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
          const { 0: width, 1: height, 2: format, 3: type, 4: pixels, 5: from } = rest;
          const area = [width | 0, height | 0, 1];
          upload(s, C.texSubImage2D, [target, level, x, y, area[0], area[1], format >>> 0, type >>> 0], type >>> 0, area, pixels, from, true);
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
      compressedTexImage2D(target, level, format, width, height, border, data, from, count) {
        uploadBlocks(stateOf(this), C.compressedTexImage, [target >>> 0, level | 0, format >>> 0, width | 0, height | 0, 1, border | 0], 0, data, from, count);
      }
      compressedTexSubImage2D(target, level, x, y, width, height, format, data, from, count) {
        uploadBlocks(stateOf(this), C.compressedTexSubImage,
          [target >>> 0, level | 0, x | 0, y | 0, 0, width | 0, height | 0, 1, format >>> 0], 0, data, from, count);
      }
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
      drawArrays(mode, first, count) { arrays(stateOf(this), mode, first, count, 1); }
      drawElements(mode, count, type, offset) { elements(stateOf(this), mode, count, type, offset, 1); }
      readPixels(x, y, width, height, format, type, pixels, from) {
        const s = stateOf(this);
        x |= 0;
        y |= 0;
        width |= 0;
        height |= 0;
        format >>>= 0;
        type >>>= 0;
        if (pixels === null || pixels === undefined) return fail(s, INVALID_VALUE);
        // Into a buffer.
        if (s.two && typeof pixels !== 'object') return void run(s, C.readPixels, null, x, y, width, height, format, type, 2, size(pixels));
        if (!ArrayBuffer.isView(pixels)) throw new TypeError('the pixels are not an array');
        if (!suits(type, pixels)) return fail(s, INVALID_OPERATION);
        // Not more than there can be, as some pages give all of their memory.
        if (s.two) pixels = part(s, pixels, from);
        if (pixels === undefined) return;
        const { 0: row, 1: left, 2: before } = s.pack;
        const line = (Math.max(width, row, 0) + left) * (type === 0x1401 ? 4 : 16) + 8;
        const most = Math.min(pixels.byteLength, line * (Math.max(height, 0) + before));
        const into = new Uint8Array(pixels.buffer, pixels.byteOffset, most);
        const read = run(s, C.readPixels, into, x, y, width, height, format, type);
        if (read !== null) into.set(read);
      }
    }
    tag(WebGLRenderingContext);

    // What only the newer version has. The rest is put there below.
    class WebGL2RenderingContext {
      constructor(key, s) {
        illegalKey(key);
        states.set(this, s);
      }

      // ----- buffers and attributes -----
      copyBufferSubData(read, write, from, to, count) {
        run(stateOf(this), C.copyBufferSubData, null, read >>> 0, write >>> 0, size(from), size(to), size(count));
      }
      getBufferSubData(target, offset, into, from, count) {
        const s = stateOf(this);
        if (!ArrayBuffer.isView(into)) throw new TypeError('the array is not one');
        into = part(s, into, from, count);
        if (into === undefined) return;
        into = new Uint8Array(into.buffer, into.byteOffset, into.byteLength);
        const read = run(s, C.getBufferSubData, null, target >>> 0, size(offset), into.length);
        if (read !== null) into.set(read);
      }
      vertexAttribI4i(index, x, y, z, w) { attribute(this, index, [x | 0, y | 0, z | 0, w | 0], 1); }
      vertexAttribI4ui(index, x, y, z, w) { attribute(this, index, [x >>> 0, y >>> 0, z >>> 0, w >>> 0], 2); }
      vertexAttribI4iv(index, v) {
        v = intsOf(v);
        if (v.length < 4) return fail(stateOf(this), INVALID_VALUE);
        attribute(this, index, v, 1);
      }
      vertexAttribI4uiv(index, v) {
        v = unsignedOf(v);
        if (v.length < 4) return fail(stateOf(this), INVALID_VALUE);
        attribute(this, index, v, 2);
      }
      vertexAttribIPointer(index, count, type, stride, offset) {
        run(stateOf(this), C.vertexAttribPointer, null, index >>> 0, count | 0, type >>> 0, 0, stride | 0, size(offset), 1);
      }
      vertexAttribDivisor(index, every) { run(stateOf(this), C.vertexAttribDivisor, null, index >>> 0, every >>> 0); }
      createVertexArray() { return make(stateOf(this), ARRAY); }
      deleteVertexArray(array) { drop(stateOf(this), ARRAY, array); }
      isVertexArray(array) { return is(stateOf(this), ARRAY, array); }
      bindVertexArray(array) { bindArray(stateOf(this), array); }

      // ----- blocks of uniforms -----
      bindBufferBase(target, index, buffer) {
        const s = stateOf(this);
        const id = idOf(s, buffer, BUFFER);
        if (id >= 0) run(s, C.bindBufferRange, null, target >>> 0, index >>> 0, id);
      }
      bindBufferRange(target, index, buffer, offset, count) {
        const s = stateOf(this);
        const id = idOf(s, buffer, BUFFER);
        if (id >= 0) run(s, C.bindBufferRange, null, target >>> 0, index >>> 0, id, size(offset), size(count));
      }
      getIndexedParameter(target, index) {
        const s = stateOf(this);
        target >>>= 0;
        const value = run(s, C.getIndexedParameter, null, target, index >>> 0);
        return value !== null && (target === 0x8c8f || target === 0x8a28) ? objectOf(s, BUFFER, value) : value;
      }
      getUniformBlockIndex(program, name) {
        const s = stateOf(this);
        const id = idOf(s, program, PROGRAM, true);
        name = `${name}`;
        return (id > 0 ? run(s, C.getUniformBlockIndex, name, id) : null) ?? 0xffffffff;
      }
      getUniformIndices(program, names) {
        const s = stateOf(this);
        const id = idOf(s, program, PROGRAM, true);
        const text = textOf(names);
        return id > 0 ? run(s, C.getUniformIndices, text, id) : null;
      }
      getActiveUniforms(program, places, name) {
        const s = stateOf(this);
        const id = idOf(s, program, PROGRAM, true);
        const list = new Uint32Array(places);
        name >>>= 0;
        const found = id > 0 ? run(s, C.getActiveUniforms, list, id, name) : null;
        return found !== null && name === 0x8a3e ? listMap(found, Boolean) : found; // UNIFORM_IS_ROW_MAJOR
      }
      getActiveUniformBlockParameter(program, index, name) {
        const s = stateOf(this);
        const id = idOf(s, program, PROGRAM, true);
        name >>>= 0;
        const found = id > 0 ? run(s, C.getActiveUniformBlockParameter, null, id, index >>> 0, name) : null;
        return found !== null && name === 0x8a43 ? new Uint32Array(found) : found;
      }
      getActiveUniformBlockName(program, index) {
        const s = stateOf(this);
        const id = idOf(s, program, PROGRAM, true);
        return id > 0 ? run(s, C.getActiveUniformBlockName, null, id, index >>> 0) : null;
      }
      uniformBlockBinding(program, index, binding) {
        const s = stateOf(this);
        const id = idOf(s, program, PROGRAM, true);
        if (id > 0) run(s, C.uniformBlockBinding, null, id, index >>> 0, binding >>> 0);
      }
      getFragDataLocation(program, name) {
        const s = stateOf(this);
        const id = idOf(s, program, PROGRAM, true);
        name = `${name}`;
        return (id > 0 ? run(s, C.getFragDataLocation, name, id) : null) ?? -1;
      }
      uniform1ui(location, x) { uniform(stateOf(this), location, 2, 1, 1, null, x >>> 0); }
      uniform2ui(location, x, y) { uniform(stateOf(this), location, 2, 1, 2, null, x >>> 0, y >>> 0); }
      uniform3ui(location, x, y, z) { uniform(stateOf(this), location, 2, 1, 3, null, x >>> 0, y >>> 0, z >>> 0); }
      uniform4ui(location, x, y, z, w) { uniform(stateOf(this), location, 2, 1, 4, null, x >>> 0, y >>> 0, z >>> 0, w >>> 0); }
      uniform1uiv(location, v, from, count) { uniformList(this, location, 2, 1, unsignedOf(v), from, count); }
      uniform2uiv(location, v, from, count) { uniformList(this, location, 2, 2, unsignedOf(v), from, count); }
      uniform3uiv(location, v, from, count) { uniformList(this, location, 2, 3, unsignedOf(v), from, count); }
      uniform4uiv(location, v, from, count) { uniformList(this, location, 2, 4, unsignedOf(v), from, count); }
      uniformMatrix2x3fv(location, transpose, v, from, count) { matrix(this, location, transpose, v, 2, 3, from, count); }
      uniformMatrix2x4fv(location, transpose, v, from, count) { matrix(this, location, transpose, v, 2, 4, from, count); }
      uniformMatrix3x2fv(location, transpose, v, from, count) { matrix(this, location, transpose, v, 3, 2, from, count); }
      uniformMatrix3x4fv(location, transpose, v, from, count) { matrix(this, location, transpose, v, 3, 4, from, count); }
      uniformMatrix4x2fv(location, transpose, v, from, count) { matrix(this, location, transpose, v, 4, 2, from, count); }
      uniformMatrix4x3fv(location, transpose, v, from, count) { matrix(this, location, transpose, v, 4, 3, from, count); }

      // ----- textures and samplers -----
      texStorage2D(target, levels, format, width, height) {
        run(stateOf(this), C.texStorage, null, target >>> 0, levels | 0, format >>> 0, width | 0, height | 0, 1);
      }
      texStorage3D(target, levels, format, width, height, depth) {
        run(stateOf(this), C.texStorage, null, target >>> 0, levels | 0, format >>> 0, width | 0, height | 0, depth | 0);
      }
      texImage3D(target, level, internal, width, height, depth, border, format, type, source, from) {
        const area = [width | 0, height | 0, depth | 0];
        type >>>= 0;
        upload(stateOf(this), C.texImage3D,
          [target >>> 0, level | 0, internal | 0, area[0], area[1], area[2], border | 0, format >>> 0, type], type, area, source, from, false);
      }
      texSubImage3D(target, level, x, y, z, width, height, depth, format, type, source, from) {
        const area = [width | 0, height | 0, depth | 0];
        type >>>= 0;
        upload(stateOf(this), C.texSubImage3D,
          [target >>> 0, level | 0, x | 0, y | 0, z | 0, area[0], area[1], area[2], format >>> 0, type], type, area, source, from, true);
      }
      copyTexSubImage3D(target, level, toX, toY, toZ, x, y, width, height) {
        run(stateOf(this), C.copyTexSubImage3D, null, target >>> 0, level | 0, toX | 0, toY | 0, toZ | 0, x | 0, y | 0, width | 0, height | 0);
      }
      compressedTexImage3D(target, level, format, width, height, depth, border, data, from, count) {
        uploadBlocks(stateOf(this), C.compressedTexImage,
          [target >>> 0, level | 0, format >>> 0, width | 0, height | 0, depth | 0, border | 0], 1, data, from, count);
      }
      compressedTexSubImage3D(target, level, x, y, z, width, height, depth, format, data, from, count) {
        uploadBlocks(stateOf(this), C.compressedTexSubImage,
          [target >>> 0, level | 0, x | 0, y | 0, z | 0, width | 0, height | 0, depth | 0, format >>> 0], 1, data, from, count);
      }
      createSampler() { return make(stateOf(this), SAMPLER); }
      deleteSampler(sampler) { drop(stateOf(this), SAMPLER, sampler); }
      isSampler(sampler) { return is(stateOf(this), SAMPLER, sampler); }
      bindSampler(unit, sampler) {
        const s = stateOf(this);
        const id = idOf(s, sampler, SAMPLER);
        if (id >= 0) run(s, C.bindSampler, null, unit >>> 0, id);
      }
      samplerParameteri(sampler, name, value) {
        const s = stateOf(this);
        const id = idOf(s, sampler, SAMPLER, true);
        if (id > 0) run(s, C.samplerParameter, null, id, name >>> 0, value | 0);
      }
      samplerParameterf(sampler, name, value) {
        const s = stateOf(this);
        const id = idOf(s, sampler, SAMPLER, true);
        if (id > 0) run(s, C.samplerParameter, null, id, name >>> 0, value);
      }
      getSamplerParameter(sampler, name) {
        const s = stateOf(this);
        const id = idOf(s, sampler, SAMPLER, true);
        return id > 0 ? run(s, C.getSamplerParameter, null, id, name >>> 0) : null;
      }

      // ----- framebuffers -----
      framebufferTextureLayer(target, attachment, texture, level, layer) {
        const s = stateOf(this);
        const id = idOf(s, texture, TEXTURE);
        if (id >= 0) run(s, C.framebufferTextureLayer, null, target >>> 0, attachment >>> 0, id, level | 0, layer | 0);
      }
      renderbufferStorageMultisample(target, samples, format, width, height) {
        run(stateOf(this), C.renderbufferStorage, null, target >>> 0, format >>> 0, width | 0, height | 0, samples | 0);
      }
      getInternalformatParameter(target, format, name) {
        const found = run(stateOf(this), C.getInternalformatParameter, null, target >>> 0, format >>> 0, name >>> 0);
        return found === null ? null : new Int32Array(found);
      }
      // What they allow to forget is kept.
      invalidateFramebuffer(target) { hasTarget(stateOf(this), target); }
      invalidateSubFramebuffer(target) { hasTarget(stateOf(this), target); }
      drawBuffers(list) { run(stateOf(this), C.drawBuffers, null, ...each(listMap([...each(pageSequence(list))], (v) => v >>> 0))); }
      readBuffer(place) { run(stateOf(this), C.readBuffer, null, place >>> 0); }
      blitFramebuffer(a, b, c, d, e, f, g, h, mask, filter) {
        paint(stateOf(this), C.blitFramebuffer, a | 0, b | 0, c | 0, d | 0, e | 0, f | 0, g | 0, h | 0, mask >>> 0, filter >>> 0);
      }
      clearBufferfv(buffer, index, v, from) { clearList(this, buffer, index, 0, floatsOf(v), from); }
      clearBufferiv(buffer, index, v, from) { clearList(this, buffer, index, 1, intsOf(v), from); }
      clearBufferuiv(buffer, index, v, from) { clearList(this, buffer, index, 2, unsignedOf(v), from); }
      clearBufferfi(buffer, index, depth, stencil) {
        paint(stateOf(this), C.clearBuffer, buffer >>> 0, index | 0, 3, depth, stencil | 0);
      }

      // ----- drawing -----
      drawArraysInstanced(mode, first, count, instances) { arrays(stateOf(this), mode, first, count, instances); }
      drawElementsInstanced(mode, count, type, offset, instances) { elements(stateOf(this), mode, count, type, offset, instances); }
      drawRangeElements(mode, start, end, count, type, offset) {
        const s = stateOf(this);
        if (end >>> 0 < start >>> 0) return fail(s, INVALID_VALUE);
        elements(s, mode, count, type, offset, 1);
      }

      // ----- queries and fences -----
      createQuery() { return make(stateOf(this), QUERY); }
      deleteQuery(query) { drop(stateOf(this), QUERY, query); }
      isQuery(query) { return is(stateOf(this), QUERY, query); }
      beginQuery(target, query) {
        const s = stateOf(this);
        const id = idOf(s, query, QUERY, true);
        if (id > 0) run(s, C.beginQuery, null, target >>> 0, id);
      }
      endQuery(target) { run(stateOf(this), C.endQuery, null, target >>> 0); }
      getQuery(target, name) {
        const s = stateOf(this);
        if (name >>> 0 !== 0x8865) return fail(s, INVALID_ENUM), null;
        const id = run(s, C.getQuery, null, target >>> 0);
        return id === null ? null : objectOf(s, QUERY, id);
      }
      getQueryParameter(query, name) {
        const s = stateOf(this);
        const id = idOf(s, query, QUERY, true);
        return id > 0 ? run(s, C.getQueryParameter, null, id, name >>> 0) : null;
      }
      fenceSync(condition, flags) {
        const s = stateOf(this);
        if (condition >>> 0 !== 0x9117) return fail(s, INVALID_ENUM), null;
        if (flags >>> 0 !== 0) return fail(s, INVALID_VALUE), null;
        const sync = make(s, SYNC);
        if (sync !== null) unsignaled(sync);
        return sync;
      }
      deleteSync(sync) { drop(stateOf(this), SYNC, sync); }
      isSync(sync) { return is(stateOf(this), SYNC, sync); }
      clientWaitSync(sync, flags, timeout) {
        if (arguments.length < 3) throw new TypeError('clientWaitSync requires three arguments');
        const s = stateOf(this);
        const id = idOf(s, sync, SYNC, true);
        const result = (id > 0 ? run(s, C.clientWaitSync, null, id, flags >>> 0, size(timeout)) : null) ?? 0x911d;
        if (result === 0x911b) unsignaled(sync);
        return result !== 0x911d && waiting.get(sync) === lent.glTask() ? 0x911b : result;
      }
      waitSync(sync, flags, timeout) {
        if (arguments.length < 3) throw new TypeError('waitSync requires three arguments');
        const s = stateOf(this);
        // One ordered queue per context, so a valid server wait needs no command.
        if (idOf(s, sync, SYNC, true) > 0 && (flags >>> 0 !== 0 || size(timeout) !== -1)) fail(s, INVALID_VALUE);
      }
      getSyncParameter(sync, name) {
        const s = stateOf(this);
        const id = idOf(s, sync, SYNC, true);
        name >>>= 0;
        const result = id > 0 ? run(s, C.getSyncParameter, null, id, name) : null;
        if (name !== 0x9114 || result === null) return result;
        if (result === 0x9118) unsignaled(sync);
        return waiting.get(sync) === lent.glTask() ? 0x9118 : result;
      }

      // ----- what vertices write -----
      createTransformFeedback() { return make(stateOf(this), FEEDBACK); }
      deleteTransformFeedback(feedback) { drop(stateOf(this), FEEDBACK, feedback); }
      isTransformFeedback(feedback) { return is(stateOf(this), FEEDBACK, feedback); }
      bindTransformFeedback(target, feedback) {
        const s = stateOf(this);
        const id = idOf(s, feedback, FEEDBACK);
        if (id >= 0) run(s, C.bindTransformFeedback, null, target >>> 0, id);
      }
      beginTransformFeedback(mode) { run(stateOf(this), C.beginTransformFeedback, null, mode >>> 0); }
      endTransformFeedback() { run(stateOf(this), C.endTransformFeedback, null); }
      pauseTransformFeedback() { run(stateOf(this), C.pauseTransformFeedback, null, 1); }
      resumeTransformFeedback() { run(stateOf(this), C.pauseTransformFeedback, null, 0); }
      transformFeedbackVaryings(program, names, mode) {
        const s = stateOf(this);
        const id = idOf(s, program, PROGRAM, true);
        const text = textOf(names);
        if (id > 0) run(s, C.transformFeedbackVaryings, text, id, mode >>> 0, text === '' ? 0 : 1);
      }
      getTransformFeedbackVarying(program, index) {
        const s = stateOf(this);
        const id = idOf(s, program, PROGRAM, true);
        const info = id > 0 ? run(s, C.getTransformFeedbackVarying, null, id, index >>> 0) : null;
        return info === null ? null : infoOf({ name: info[0], size: info[1], type: info[2] });
      }
    }
    // Names in one text. None has a line in it.
    const textOf = (names) => {
      let out = '';
      listEach([...each(pageSequence(names))], (name, i) => { out += (i === 0 ? '' : '\n') + `${name}`; });
      return out;
    };
    const hasTarget = (s, target) => {
      target >>>= 0;
      if (target !== 0x8d40 && target !== 0x8ca8 && target !== 0x8ca9) fail(s, INVALID_ENUM);
    };
    const clearList = (context, buffer, index, kind, v, from) => {
      const s = stateOf(context);
      buffer >>>= 0;
      from = size(from);
      if (from < 0 || v.length - from < (buffer === 0x1800 ? 4 : 1)) return fail(s, INVALID_VALUE);
      paint(s, C.clearBuffer, buffer, index | 0, kind, v[from], v[from + 1] ?? 0, v[from + 2] ?? 0, v[from + 3] ?? 0);
    };
    for (const key of each(Object.getOwnPropertyNames(WebGLRenderingContext.prototype))) {
      if (key !== 'constructor') defineProperty(WebGL2RenderingContext.prototype, key, getOwnPropertyDescriptor(WebGLRenderingContext.prototype, key));
    }
    tag(WebGL2RenderingContext);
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
    const listOfTwo = 'READ_BUFFER c02 UNPACK_ROW_LENGTH cf2 UNPACK_SKIP_ROWS cf3 UNPACK_SKIP_PIXELS cf4 PACK_ROW_LENGTH d02 PACK_SKIP_ROWS d03 '
      + 'PACK_SKIP_PIXELS d04 COLOR 1800 DEPTH 1801 STENCIL 1802 RED 1903 RGB8 8051 RGB10_A2 8059 TEXTURE_BINDING_3D 806a '
      + 'UNPACK_SKIP_IMAGES 806d UNPACK_IMAGE_HEIGHT 806e TEXTURE_3D 806f TEXTURE_WRAP_R 8072 MAX_3D_TEXTURE_SIZE 8073 '
      + 'UNSIGNED_INT_2_10_10_10_REV 8368 MAX_ELEMENTS_VERTICES 80e8 MAX_ELEMENTS_INDICES 80e9 TEXTURE_MIN_LOD 813a '
      + 'TEXTURE_MAX_LOD 813b TEXTURE_BASE_LEVEL 813c TEXTURE_MAX_LEVEL 813d MIN 8007 MAX 8008 DEPTH_COMPONENT24 81a6 '
      + 'MAX_TEXTURE_LOD_BIAS 84fd TEXTURE_COMPARE_MODE 884c TEXTURE_COMPARE_FUNC 884d CURRENT_QUERY 8865 QUERY_RESULT 8866 '
      + 'QUERY_RESULT_AVAILABLE 8867 STREAM_READ 88e1 STREAM_COPY 88e2 STATIC_READ 88e5 STATIC_COPY 88e6 DYNAMIC_READ 88e9 '
      + 'DYNAMIC_COPY 88ea MAX_DRAW_BUFFERS 8824 DRAW_BUFFER0 8825 DRAW_BUFFER1 8826 DRAW_BUFFER2 8827 DRAW_BUFFER3 8828 '
      + 'DRAW_BUFFER4 8829 DRAW_BUFFER5 882a DRAW_BUFFER6 882b DRAW_BUFFER7 882c DRAW_BUFFER8 882d DRAW_BUFFER9 882e '
      + 'DRAW_BUFFER10 882f DRAW_BUFFER11 8830 DRAW_BUFFER12 8831 DRAW_BUFFER13 8832 DRAW_BUFFER14 8833 DRAW_BUFFER15 8834 '
      + 'MAX_FRAGMENT_UNIFORM_COMPONENTS 8b49 MAX_VERTEX_UNIFORM_COMPONENTS 8b4a SAMPLER_3D 8b5f SAMPLER_2D_SHADOW 8b62 '
      + 'FRAGMENT_SHADER_DERIVATIVE_HINT 8b8b PIXEL_PACK_BUFFER 88eb PIXEL_UNPACK_BUFFER 88ec PIXEL_PACK_BUFFER_BINDING 88ed '
      + 'PIXEL_UNPACK_BUFFER_BINDING 88ef FLOAT_MAT2x3 8b65 FLOAT_MAT2x4 8b66 FLOAT_MAT3x2 8b67 FLOAT_MAT3x4 8b68 FLOAT_MAT4x2 8b69 '
      + 'FLOAT_MAT4x3 8b6a SRGB 8c40 SRGB8 8c41 SRGB8_ALPHA8 8c43 COMPARE_REF_TO_TEXTURE 884e RGBA32F 8814 RGB32F 8815 RGBA16F 881a '
      + 'RGB16F 881b VERTEX_ATTRIB_ARRAY_INTEGER 88fd MAX_ARRAY_TEXTURE_LAYERS 88ff MIN_PROGRAM_TEXEL_OFFSET 8904 '
      + 'MAX_PROGRAM_TEXEL_OFFSET 8905 MAX_VARYING_COMPONENTS 8b4b TEXTURE_2D_ARRAY 8c1a TEXTURE_BINDING_2D_ARRAY 8c1d '
      + 'R11F_G11F_B10F 8c3a UNSIGNED_INT_10F_11F_11F_REV 8c3b RGB9_E5 8c3d UNSIGNED_INT_5_9_9_9_REV 8c3e '
      + 'TRANSFORM_FEEDBACK_BUFFER_MODE 8c7f MAX_TRANSFORM_FEEDBACK_SEPARATE_COMPONENTS 8c80 TRANSFORM_FEEDBACK_VARYINGS 8c83 '
      + 'TRANSFORM_FEEDBACK_BUFFER_START 8c84 TRANSFORM_FEEDBACK_BUFFER_SIZE 8c85 TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN 8c88 '
      + 'RASTERIZER_DISCARD 8c89 MAX_TRANSFORM_FEEDBACK_INTERLEAVED_COMPONENTS 8c8a MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS 8c8b '
      + 'INTERLEAVED_ATTRIBS 8c8c SEPARATE_ATTRIBS 8c8d TRANSFORM_FEEDBACK_BUFFER 8c8e TRANSFORM_FEEDBACK_BUFFER_BINDING 8c8f '
      + 'RGBA32UI 8d70 RGB32UI 8d71 RGBA16UI 8d76 RGB16UI 8d77 RGBA8UI 8d7c RGB8UI 8d7d RGBA32I 8d82 RGB32I 8d83 RGBA16I 8d88 '
      + 'RGB16I 8d89 RGBA8I 8d8e RGB8I 8d8f RED_INTEGER 8d94 RGB_INTEGER 8d98 RGBA_INTEGER 8d99 SAMPLER_2D_ARRAY 8dc1 '
      + 'SAMPLER_2D_ARRAY_SHADOW 8dc4 SAMPLER_CUBE_SHADOW 8dc5 UNSIGNED_INT_VEC2 8dc6 UNSIGNED_INT_VEC3 8dc7 UNSIGNED_INT_VEC4 8dc8 '
      + 'INT_SAMPLER_2D 8dca INT_SAMPLER_3D 8dcb INT_SAMPLER_CUBE 8dcc INT_SAMPLER_2D_ARRAY 8dcf UNSIGNED_INT_SAMPLER_2D 8dd2 '
      + 'UNSIGNED_INT_SAMPLER_3D 8dd3 UNSIGNED_INT_SAMPLER_CUBE 8dd4 UNSIGNED_INT_SAMPLER_2D_ARRAY 8dd7 DEPTH_COMPONENT32F 8cac '
      + 'DEPTH32F_STENCIL8 8cad FLOAT_32_UNSIGNED_INT_24_8_REV 8dad FRAMEBUFFER_ATTACHMENT_COLOR_ENCODING 8210 '
      + 'FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE 8211 FRAMEBUFFER_ATTACHMENT_RED_SIZE 8212 FRAMEBUFFER_ATTACHMENT_GREEN_SIZE 8213 '
      + 'FRAMEBUFFER_ATTACHMENT_BLUE_SIZE 8214 FRAMEBUFFER_ATTACHMENT_ALPHA_SIZE 8215 FRAMEBUFFER_ATTACHMENT_DEPTH_SIZE 8216 '
      + 'FRAMEBUFFER_ATTACHMENT_STENCIL_SIZE 8217 FRAMEBUFFER_DEFAULT 8218 UNSIGNED_INT_24_8 84fa DEPTH24_STENCIL8 88f0 '
      + 'UNSIGNED_NORMALIZED 8c17 DRAW_FRAMEBUFFER_BINDING 8ca6 READ_FRAMEBUFFER 8ca8 DRAW_FRAMEBUFFER 8ca9 '
      + 'READ_FRAMEBUFFER_BINDING 8caa RENDERBUFFER_SAMPLES 8cab FRAMEBUFFER_ATTACHMENT_TEXTURE_LAYER 8cd4 MAX_COLOR_ATTACHMENTS 8cdf '
      + 'COLOR_ATTACHMENT1 8ce1 COLOR_ATTACHMENT2 8ce2 COLOR_ATTACHMENT3 8ce3 COLOR_ATTACHMENT4 8ce4 COLOR_ATTACHMENT5 8ce5 '
      + 'COLOR_ATTACHMENT6 8ce6 COLOR_ATTACHMENT7 8ce7 COLOR_ATTACHMENT8 8ce8 COLOR_ATTACHMENT9 8ce9 COLOR_ATTACHMENT10 8cea '
      + 'COLOR_ATTACHMENT11 8ceb COLOR_ATTACHMENT12 8cec COLOR_ATTACHMENT13 8ced COLOR_ATTACHMENT14 8cee COLOR_ATTACHMENT15 8cef '
      + 'FRAMEBUFFER_INCOMPLETE_MULTISAMPLE 8d56 MAX_SAMPLES 8d57 HALF_FLOAT 140b RG 8227 RG_INTEGER 8228 R8 8229 RG8 822b R16F 822d '
      + 'R32F 822e RG16F 822f RG32F 8230 R8I 8231 R8UI 8232 R16I 8233 R16UI 8234 R32I 8235 R32UI 8236 RG8I 8237 RG8UI 8238 RG16I 8239 '
      + 'RG16UI 823a RG32I 823b RG32UI 823c VERTEX_ARRAY_BINDING 85b5 R8_SNORM 8f94 RG8_SNORM 8f95 RGB8_SNORM 8f96 RGBA8_SNORM 8f97 '
      + 'SIGNED_NORMALIZED 8f9c COPY_READ_BUFFER 8f36 COPY_WRITE_BUFFER 8f37 COPY_READ_BUFFER_BINDING 8f36 '
      + 'COPY_WRITE_BUFFER_BINDING 8f37 UNIFORM_BUFFER 8a11 UNIFORM_BUFFER_BINDING 8a28 UNIFORM_BUFFER_START 8a29 '
      + 'UNIFORM_BUFFER_SIZE 8a2a MAX_VERTEX_UNIFORM_BLOCKS 8a2b MAX_FRAGMENT_UNIFORM_BLOCKS 8a2d MAX_COMBINED_UNIFORM_BLOCKS 8a2e '
      + 'MAX_UNIFORM_BUFFER_BINDINGS 8a2f MAX_UNIFORM_BLOCK_SIZE 8a30 MAX_COMBINED_VERTEX_UNIFORM_COMPONENTS 8a31 '
      + 'MAX_COMBINED_FRAGMENT_UNIFORM_COMPONENTS 8a33 UNIFORM_BUFFER_OFFSET_ALIGNMENT 8a34 ACTIVE_UNIFORM_BLOCKS 8a36 '
      + 'UNIFORM_TYPE 8a37 UNIFORM_SIZE 8a38 UNIFORM_BLOCK_INDEX 8a3a UNIFORM_OFFSET 8a3b UNIFORM_ARRAY_STRIDE 8a3c '
      + 'UNIFORM_MATRIX_STRIDE 8a3d UNIFORM_IS_ROW_MAJOR 8a3e UNIFORM_BLOCK_BINDING 8a3f UNIFORM_BLOCK_DATA_SIZE 8a40 '
      + 'UNIFORM_BLOCK_ACTIVE_UNIFORMS 8a42 UNIFORM_BLOCK_ACTIVE_UNIFORM_INDICES 8a43 UNIFORM_BLOCK_REFERENCED_BY_VERTEX_SHADER 8a44 '
      + 'UNIFORM_BLOCK_REFERENCED_BY_FRAGMENT_SHADER 8a46 INVALID_INDEX ffffffff MAX_VERTEX_OUTPUT_COMPONENTS 9122 '
      + 'MAX_FRAGMENT_INPUT_COMPONENTS 9125 MAX_SERVER_WAIT_TIMEOUT 9111 OBJECT_TYPE 9112 SYNC_CONDITION 9113 SYNC_STATUS 9114 '
      + 'SYNC_FLAGS 9115 SYNC_FENCE 9116 SYNC_GPU_COMMANDS_COMPLETE 9117 UNSIGNALED 9118 SIGNALED 9119 ALREADY_SIGNALED 911a '
      + 'TIMEOUT_EXPIRED 911b CONDITION_SATISFIED 911c WAIT_FAILED 911d SYNC_FLUSH_COMMANDS_BIT 1 VERTEX_ATTRIB_ARRAY_DIVISOR 88fe '
      + 'ANY_SAMPLES_PASSED 8c2f ANY_SAMPLES_PASSED_CONSERVATIVE 8d6a SAMPLER_BINDING 8919 RGB10_A2UI 906f INT_2_10_10_10_REV 8d9f '
      + 'TRANSFORM_FEEDBACK 8e22 TRANSFORM_FEEDBACK_PAUSED 8e23 TRANSFORM_FEEDBACK_ACTIVE 8e24 TRANSFORM_FEEDBACK_BINDING 8e25 '
      + 'TEXTURE_IMMUTABLE_FORMAT 912f MAX_ELEMENT_INDEX 8d6b TEXTURE_IMMUTABLE_LEVELS 82df MAX_CLIENT_WAIT_TIMEOUT_WEBGL 9247 '
      + 'RGBA8 8058 TIMEOUT_IGNORED -1';
    const define = (words, classes) => {
      for (let i = 0; i < words.length; i += 2) {
        const value = parseInt(words[i + 1], 16);
        for (const target of each(classes)) {
          defineProperty(target, words[i], { value, enumerable: true });
          defineProperty(target.prototype, words[i], { value, enumerable: true });
        }
      }
    };
    define(words, [WebGLRenderingContext, WebGL2RenderingContext]);
    define(listOfTwo.split(' '), [WebGL2RenderingContext]);

    const interfaces = {
      WebGLRenderingContext, WebGL2RenderingContext, WebGLObject, WebGLUniformLocation, WebGLContextEvent,
      WebGLActiveInfo: infoOf({}).constructor, WebGLShaderPrecisionFormat: precisionOf({}).constructor,
    };
    for (const kind of each(kinds)) interfaces[kind.name] = kind;
    return {
      interfaces,
      // What `contexts` in prelude_canvas.js keeps of such a context, or null if there is none to be had.
      open(canvas, options, two = false) {
        const on = (name, otherwise) => { const v = options?.[name]; return v === undefined ? otherwise : !!v; };
        const attributes = {
          alpha: on('alpha', true), antialias: on('antialias', true), depth: on('depth', true), desynchronized: false,
          failIfMajorPerformanceCaveat: on('failIfMajorPerformanceCaveat', false), powerPreference: 'default', premultipliedAlpha: on('premultipliedAlpha', true),
          preserveDrawingBuffer: on('preserveDrawingBuffer', false), stencil: on('stencil', false),
        };
        const s = {
          id: 0, canvas, two, attributes, info: null, lost: false, retry: false, simulated: false, restorable: false, restoring: false,
          life: 0, size: [0, 0], objects: [], created: [], deleted: null, scheduled: false, extensions: null, unpack: newUnpack(), pack: [0, 0, 0],
        };
        const context = new (two ? WebGL2RenderingContext : WebGLRenderingContext)(only, s);
        const { width, height } = canvas;
        s.id = lent.canvasOpen(context, canvas instanceof Element ? canvas : null, width, height);
        if (s.id === 0) return null;
        if (!open(s, width, height)) return null;
        return {
          id: s.id,
          context,
          two,
          // Brings what was drawn to where the canvas is read.
          present: () => show(s),
          // Transfer takes the drawing buffer immediately, even before the page is painted.
          leave() {
            if (run(s, C.resize, null, s.size[0], s.size[1]) === null) resizeFailed(s);
            s.info = null;
          },
          resized(w, h) {
            const got = run(s, C.resize, null, w, h);
            // A failed allocation leaves the old drawing buffer in the helper.
            if (got === null) return resizeFailed(s);
            s.size = got;
            s.info = null;
            drawn.add(s);
            lent.glPending();
          },
        };
      },
      flush() { for (const s of each(drawn)) show(s); },
    };
  };
  let webglParts;
  const webgl = () => webglParts ??= makeWebGL();
