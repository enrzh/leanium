
  // ===== prelude_audio.js: Web Audio, see audio/mod.rs =====

  section('Worklet AudioWorklet AudioWorkletNode AudioParamMap BaseAudioContext AudioContext webkitAudioContext OfflineAudioContext webkitOfflineAudioContext AudioBuffer AudioNode AudioParam '
    + 'AudioDestinationNode AudioListener AudioScheduledSourceNode AudioBufferSourceNode OscillatorNode ConstantSourceNode PeriodicWave GainNode '
    + 'BiquadFilterNode IIRFilterNode AnalyserNode StereoPannerNode PannerNode DynamicsCompressorNode DelayNode ConvolverNode WaveShaperNode '
    + 'ChannelSplitterNode ChannelMergerNode MediaElementAudioSourceNode MediaStreamAudioSourceNode MediaStreamAudioDestinationNode MediaStreamTrackAudioSourceNode OfflineAudioCompletionEvent', () => {
    const lent = native.part(10);
    const fail = (name, why) => { throw new DOMException(why, name); };
    const noRoom = () => fail('NotSupportedError', 'there is no memory for so much sound');
    const real = (v) => {
      v = +v;
      if (v - v !== 0) throw new TypeError('the number is not finite');
      return v;
    };
    const time = (v) => {
      v = real(v);
      if (v < 0) throw new RangeError('the time is before the start');
      return v;
    };
    // Floats that have come as bytes.
    const floats = (bytes) => new Float32Array(bytes.buffer);
    // What is known of the objects of a page: none of it is on them.
    const buffers = new WeakMap(), contexts = new WeakMap(), nodes = new WeakMap(), params = new WeakMap(), waves = new WeakMap();
    const need = (map, object) => map.get(object) ?? guard(object);
    // Contexts that are not closed, and decodings: number -> what they are told.
    const open = new Map(), decodings = new Map();

    // ----- buffers -----

    class AudioBuffer {
      constructor(options) {
        if (options === only) return;
        const length = options.length >>> 0, count = (options.numberOfChannels ?? 1) >>> 0, rate = real(options.sampleRate);
        if (length === 0 || count === 0 || count > 32 || rate < 3000 || rate > 384_000) fail('NotSupportedError', 'there are no such buffers');
        const arrays = [];
        for (let i = 0; i < count; i++) listPush(arrays, new Float32Array(length));
        buffers.set(this, { arrays, id: 0, length, count, rate });
      }
      get sampleRate() { return need(buffers, this).rate; }
      get length() { return need(buffers, this).length; }
      get duration() { const b = need(buffers, this); return b.length / b.rate; }
      get numberOfChannels() { return need(buffers, this).count; }
      getChannelData(i) {
        const b = need(buffers, this);
        if ((i >>>= 0) >= b.count) fail('IndexSizeError', 'there is no such channel');
        return arraysOf(b)[i];
      }
      copyFromChannel(to, i, start = 0) {
        const from = this.getChannelData(i);
        for (let k = 0, at = start >>> 0; k < to.length && at < from.length; k++, at++) to[k] = from[at];
      }
      copyToChannel(from, i, start = 0) {
        const to = this.getChannelData(i);
        for (let k = 0, at = start >>> 0; k < from.length && at < to.length; k++, at++) to[at] = from[k];
      }
    }
    tag(AudioBuffer);
    // From now on, script may change them.
    const arraysOf = (b) => {
      if (b.arrays === null) {
        const arrays = [];
        for (let i = 0; i < b.count; i++) listPush(arrays, floats(lent.audioBuffer(0, b.id, i)));
        b.arrays = arrays;
        lent.audioBuffer(1, b.id);
      }
      return b.arrays;
    };
    const bufferOf = (known) => {
      const buffer = new AudioBuffer(only);
      buffers.set(buffer, known);
      if (known.id !== 0) lent.audioBuffer(2, known.id, buffer);
      return buffer;
    };

    // ----- parameters -----

    class AudioParam {
      constructor(key) { guard(key); }
      get value() { return tellParam(this, 0); }
      set value(v) {
        const p = need(params, this);
        v = real(v);
        tellParam(this, 1, Math.min(Math.max(v, p.min), p.max));
      }
      get defaultValue() { return need(params, this).first; }
      get minValue() { return need(params, this).min; }
      get maxValue() { return need(params, this).max; }
      get automationRate() { return need(params, this).slow ? 'k-rate' : 'a-rate'; }
      set automationRate(v) {
        const p = need(params, this);
        if (v !== 'k-rate' && v !== 'a-rate') return;
        if (p.fixed && !(v === 'k-rate')) fail('InvalidStateError', 'this parameter has one value for each block');
        p.slow = v === 'k-rate';
        tellParam(this, 9, p.slow ? 1 : 0);
      }
      setValueAtTime(v, at) { return plan(this, 2, v, at); }
      linearRampToValueAtTime(v, at) { return plan(this, 3, v, at); }
      exponentialRampToValueAtTime(v, at) {
        if (real(v) === 0) throw new RangeError('it never gets to 0');
        return plan(this, 4, v, at);
      }
      setTargetAtTime(v, at, constant) { return plan(this, 5, v, at, time(constant)); }
      setValueCurveAtTime(values, at, duration) {
        const curve = new Float32Array(values);
        if (curve.length < 2) fail('InvalidStateError', 'a curve has two values at least');
        for (let i = 0; i < curve.length; i++) real(curve[i]);
        duration = real(duration);
        if (duration <= 0) throw new RangeError('the curve has no length');
        tellParam(this, 6, curve, time(at), duration);
        return this;
      }
      cancelScheduledValues(at) { tellParam(this, 7, 0, time(at)); return this; }
      cancelAndHoldAtTime(at) { tellParam(this, 8, 0, time(at)); return this; }
    }
    tag(AudioParam);
    const tellParam = (param, what, a = 0, b = 0, c = 0) => {
      const p = need(params, param);
      const value = lent.audioParam(what, p.context.id, p.id, p.index, a, b, c);
      if (what === 1) p.last = a;
      // Of a context that is closed.
      return value ?? p.last;
    };
    const plan = (param, what, v, at, more) => {
      tellParam(param, what, real(v), time(at), more);
      return param;
    };
    const paramOf = (object, index) => {
      const n = need(nodes, object);
      if (n.params[index] !== undefined) return n.params[index];
      const param = new AudioParam(only);
      // It holds its node.
      const p = { context: n.context, id: n.id, node: object, index, last: 0, first: 0, min: 0, max: 0, slow: n.fixed, fixed: n.fixed };
      params.set(param, p);
      p.min = tellParam(param, 10);
      p.max = n.most > 0 ? n.most : tellParam(param, 11);
      p.first = p.last = tellParam(param, 0);
      n.params[index] = param;
      return param;
    };

    // ----- nodes -----

    const modes = ['max', 'clamped-max', 'explicit'], meanings = ['speakers', 'discrete'];
    const setUp = (node, owner, kind, about = {}) => {
      const context = need(contexts, owner);
      const { inputs = 1, outputs = 1, most = 0, factors, count = 2, mode = 0, meaning = 0, fixed = false } = about;
      const id = lent.audioNode(context.id, node, kind, inputs, outputs, most, factors, about.worker, about.processor);
      if (id === 0 && !context.over) fail('NotSupportedError', 'there are too many nodes');
      const known = { context, owner, id, most, inputs, outputs, count, mode, meaning, fixed, destinationSettings: null, params: {} };
      nodes.set(node, known);
      return known;
    };
    const tellNode = (node, what, ...more) => {
      const n = need(nodes, node);
      lent.audioDo(what, n.context.id, n.id, ...each(more));
    };
    const mix = (node) => {
      const n = need(nodes, node);
      tellNode(node, 0, n.count, n.mode, n.meaning);
    };
    // What each constructor takes in its dictionary: parameters by their names, and attributes.
    const settle = (node, options, names) => {
      if (options === undefined || options === null) return;
      for (const name of each(names)) {
        const value = options[name];
        if (value === undefined) continue;
        if (params.has(node[name])) node[name].value = value;
        else node[name] = value;
      }
      for (const name of each(['channelCount', 'channelCountMode', 'channelInterpretation'])) {
        if (options[name] !== undefined) node[name] = options[name];
      }
    };
    class AudioNode extends EventTarget {
      constructor(key) { guardHeir(key); super(); }
      get context() { return need(nodes, this).owner; }
      get numberOfInputs() { return need(nodes, this).inputs; }
      get numberOfOutputs() { return need(nodes, this).outputs; }
      get channelCount() { return need(nodes, this).count; }
      set channelCount(v) {
        const n = need(nodes, this);
        v >>>= 0;
        if (v === 0 || v > 32) fail('NotSupportedError', 'there are 1 to 32 channels');
        if (n.strict && v !== n.count) n.strict(v, n.mode);
        n.count = v;
        if (n.destinationSettings) n.destinationSettings.channelCount = v;
        mix(this);
      }
      get channelCountMode() { return modes[need(nodes, this).mode]; }
      set channelCountMode(v) {
        const n = need(nodes, this);
        const mode = listIndexOf(modes, `${v}`);
        if (mode < 0) return;
        if (n.strict && mode !== n.mode) n.strict(n.count, mode);
        n.mode = mode;
        mix(this);
      }
      get channelInterpretation() { return meanings[need(nodes, this).meaning]; }
      set channelInterpretation(v) {
        const meaning = listIndexOf(meanings, `${v}`);
        if (meaning < 0) return;
        need(nodes, this).meaning = meaning;
        mix(this);
      }
      connect(to, output = 0, input = 0) {
        const from = need(nodes, this);
        const param = params.get(to), target = param ?? nodes.get(to);
        if (target === undefined) throw new TypeError('that is neither a node nor a parameter');
        if (target.context !== from.context) fail('InvalidAccessError', 'they are of different contexts');
        if ((output >>>= 0) >= from.outputs) fail('IndexSizeError', 'there is no such output');
        if (param === undefined && (input >>>= 0) >= target.inputs) fail('IndexSizeError', 'there is no such input');
        lent.audioWire(true, from.context.id, from.id, output, target.id, param ? -1 : input, param ? param.index : -1);
        return param ? undefined : to;
      }
      disconnect(to, output, input) {
        const from = need(nodes, this);
        const { id } = from.context;
        if (to === undefined) return void lent.audioWire(false, id, from.id, -1, -1, -1, -1);
        if (typeof to === 'number') {
          if (to >>> 0 >= from.outputs) fail('IndexSizeError', 'there is no such output');
          return void lent.audioWire(false, id, from.id, to >>> 0, -1, -1, -1);
        }
        const param = params.get(to), target = param ?? nodes.get(to);
        if (target === undefined) throw new TypeError('that is neither a node nor a parameter');
        if (target.context !== from.context) fail('InvalidAccessError', 'they are of different contexts');
        lent.audioWire(false, id, from.id, output === undefined ? -1 : output >>> 0, target.id,
          param || input === undefined ? -1 : input >>> 0, param ? param.index : -1);
      }
    }
    tag(AudioNode);
    // Getters for the parameters, in the order of `ranges` in engine.rs.
    const named = (cls, names) => listEach(names.split(' '), (name, index) => {
      defineProperty(cls.prototype, name, { get() { return paramOf(this, index); }, enumerable: true, configurable: true });
    });
    // An attribute that the node keeps, after `set` has looked at it.
    const kept = (cls, name, set) => defineProperty(cls.prototype, name, {
      get() { return need(nodes, this)[name]; },
      set(v) {
        const n = need(nodes, this);
        const value = set(v, n, this);
        if (value !== undefined) n[name] = value;
      },
      enumerable: true, configurable: true,
    });
    // One whose channels cannot be set freely.
    const strictly = (n, most, fixedMode) => {
      n.strict = (count, mode) => {
        if (count > most || (fixedMode ? mode !== n.mode : mode === 0)) fail('NotSupportedError', 'this node cannot have such channels');
      };
    };

    class AudioDestinationNode extends AudioNode {
      constructor(key) { guard(key); super(heir); }
      get maxChannelCount() { return need(nodes, this).most; }
    }
    tag(AudioDestinationNode);
    class AudioListener {
      constructor(key) { guard(key); }
      setPosition(x, y, z) { this.positionX.value = x; this.positionY.value = y; this.positionZ.value = z; }
      setOrientation(x, y, z, upX, upY, upZ) {
        this.forwardX.value = x; this.forwardY.value = y; this.forwardZ.value = z;
        this.upX.value = upX; this.upY.value = upY; this.upZ.value = upZ;
      }
    }
    named(AudioListener, 'positionX positionY positionZ forwardX forwardY forwardZ upX upY upZ');
    tag(AudioListener);

    // ----- sources -----

    class AudioScheduledSourceNode extends AudioNode {
      constructor(key) { guardHeir(key); super(heir); }
      start(when = 0) { begin(this, time(when), 0, -1); }
      stop(when = 0) {
        when = time(when);
        if (!need(nodes, this).started) fail('InvalidStateError', 'it has not been started');
        tellNode(this, 4, when);
      }
    }
    defineHandlers([AudioScheduledSourceNode.prototype], ['ended']);
    tag(AudioScheduledSourceNode);
    const begin = (node, when, offset, duration) => {
      const n = need(nodes, node);
      if (n.started) fail('InvalidStateError', 'it has been started before');
      n.started = true;
      // Until it is over, which it hears.
      n.context.playing.set(n.id, node);
      if (n.sound) sendSound(n);
      tellNode(node, 3, when, offset, duration);
      run(n.context);
    };
    const sendSound = (n) => {
      const b = n.sound === null ? { arrays: [], rate: 1 } : buffers.get(n.sound);
      const done = b.arrays === null ? lent.audioData(1, n.context.id, n.id, b.id, 0) : lent.audioData(0, n.context.id, n.id, b.arrays, b.rate);
      if (!done) noRoom();
    };
    class AudioBufferSourceNode extends AudioScheduledSourceNode {
      constructor(context, options) {
        super(heir);
        const n = setUp(this, context, 3, { inputs: 0, fixed: true });
        n.sound = null; n.loop = false; n.loopStart = 0; n.loopEnd = 0;
        settle(this, options, ['buffer', 'detune', 'loop', 'loopEnd', 'loopStart', 'playbackRate']);
      }
      get buffer() { return need(nodes, this).sound; }
      set buffer(v) {
        const n = need(nodes, this);
        if (v !== null && !buffers.has(v)) throw new TypeError('that is no AudioBuffer');
        if (v !== null && n.had) fail('InvalidStateError', 'it has had a buffer before');
        n.had ||= v !== null;
        n.sound = v;
        if (n.started) sendSound(n);
      }
      start(when = 0, offset = 0, duration) {
        when = time(when);
        offset = time(offset);
        begin(this, when, offset, duration === undefined ? -1 : time(duration));
      }
    }
    named(AudioBufferSourceNode, 'playbackRate detune');
    for (const name of each(['loop', 'loopStart', 'loopEnd'])) {
      kept(AudioBufferSourceNode, name, (v, n, node) => {
        n[name] = name === 'loop' ? !!v : real(v);
        tellNode(node, 2, n.loop ? 1 : 0, n.loopStart, n.loopEnd);
      });
    }
    tag(AudioBufferSourceNode);

    class PeriodicWave {
      constructor(context, options) {
        need(contexts, context);
        const real = options?.real === undefined ? undefined : new Float32Array(options.real);
        const imag = options?.imag === undefined ? undefined : new Float32Array(options.imag);
        const length = real?.length ?? imag?.length ?? 2;
        if (length < 2 || (imag !== undefined && imag.length !== length)) fail('IndexSizeError', 'both lists have the same length, 2 at least');
        const sine = new Float32Array(length);
        if (real === undefined && imag === undefined) sine[1] = 1;
        waves.set(this, { lists: [real ?? new Float32Array(length), imag ?? sine], raw: options?.disableNormalization ? 1 : 0 });
      }
    }
    tag(PeriodicWave);
    const shapes = ['sine', 'square', 'sawtooth', 'triangle', 'custom'];
    class OscillatorNode extends AudioScheduledSourceNode {
      constructor(context, options) {
        super(heir);
        setUp(this, context, 4, { inputs: 0 }).type = 'sine';
        if (options?.periodicWave !== undefined) this.setPeriodicWave(options.periodicWave);
        else if (options?.type === 'custom') fail('InvalidStateError', 'that needs a wave');
        settle(this, options, options?.periodicWave !== undefined ? ['detune', 'frequency'] : ['detune', 'frequency', 'type']);
      }
      setPeriodicWave(wave) {
        const { lists, raw } = need(waves, wave);
        const n = need(nodes, this);
        if (!lent.audioData(4, n.context.id, n.id, lists, raw)) noRoom();
        n.type = 'custom';
      }
    }
    named(OscillatorNode, 'frequency detune');
    kept(OscillatorNode, 'type', (v, n, node) => {
      const at = listIndexOf(shapes, `${v}`);
      if (at === 4) fail('InvalidStateError', 'that needs a wave');
      if (at < 0) return;
      tellNode(node, 1, at);
      return shapes[at];
    });
    tag(OscillatorNode);

    class MediaElementAudioSourceNode extends AudioNode {
      constructor(context, options) {
        super(heir);
        const element = options.mediaElement;
        const n = setUp(this, context, 17, { inputs: 0 });
        n.element = element;
        media();
        const taken = internals.tapMedia(element, (id) => {
          tellNode(this, 11, id);
        });
        if (!taken) fail('InvalidStateError', 'the element is heard somewhere else');
        // As long as the element has it.
        run(n.context);
      }
      get mediaElement() { return need(nodes, this).element; }
    }
    tag(MediaElementAudioSourceNode);
    // The sound of a track, from a device or from another side.
    const hear = (node, context, t) => {
      const n = setUp(node, context, 17, { inputs: 0 });
      n.track = t;
      if (t.state === 'live') tellNode(node, 12, t.id);
      run(n.context);
      return n;
    };
    class MediaStreamAudioDestinationNode extends AudioNode {
      constructor(context, options) {
        super(heir);
        if (live(context).offline) throw new TypeError('a live AudioContext is required');
        the('MediaStream');
        const n = setUp(this, context, 0, { outputs: 0, mode: 2 });
        strictly(n, 2, true);
        settle(this, options, []);
        mix(this);
        const t = internals.tracks.generated(true);
        t.destination = this;
        t.settings.channelCount = n.count;
        n.destinationSettings = t.settings;
        n.stream = internals.tracks.stream(undefined, [t]);
        tellNode(this, 13, t.id);
        run(n.context);
      }
      get stream() { return need(nodes, this).stream; }
    }
    tag(MediaStreamAudioDestinationNode);
    class MediaStreamAudioSourceNode extends AudioNode {
      constructor(context, options) {
        super(heir);
        const stream = options.mediaStream;
        the('MediaStream');
        const t = internals.tracks.firstSound(stream);
        if (t === undefined) fail('InvalidStateError', 'the stream has no sound');
        hear(this, context, t).stream = stream;
      }
      get mediaStream() { return need(nodes, this).stream; }
    }
    tag(MediaStreamAudioSourceNode);
    class MediaStreamTrackAudioSourceNode extends AudioNode {
      constructor(context, options) {
        super(heir);
        the('MediaStream');
        const t = internals.tracks.of(options.mediaStreamTrack);
        if (t === undefined) throw new TypeError('this is no track');
        if (!t.sound) fail('InvalidStateError', 'the track has no sound');
        hear(this, context, t);
      }
    }
    tag(MediaStreamTrackAudioSourceNode);

    // ----- the others -----

    // Those with nothing but parameters and attributes.
    const simple = (name, kind, names, about, keys, more) => {
      const cls = { [name]: class extends AudioNode {
        constructor(context, options) {
          super(heir);
          const n = setUp(this, context, kind, about(options));
          more?.(n, options, this);
          settle(this, options, keys);
        }
      } }[name];
      if (names !== '') named(cls, names);
      tag(cls, name);
      return cls;
    };
    const plain = () => ({});
    const two = () => ({ mode: 1 });
    const GainNode = simple('GainNode', 2, 'gain', plain, ['gain']);
    const ConstantSourceNode = class ConstantSourceNode extends AudioScheduledSourceNode {
      constructor(context, options) {
        super(heir);
        setUp(this, context, 5, { inputs: 0 });
        settle(this, options, ['offset']);
      }
    };
    named(ConstantSourceNode, 'offset');
    tag(ConstantSourceNode);
    const filters = ['lowpass', 'highpass', 'bandpass', 'lowshelf', 'highshelf', 'peaking', 'notch', 'allpass'];
    const BiquadFilterNode = simple('BiquadFilterNode', 6, 'frequency detune Q gain', plain, ['type', 'Q', 'detune', 'frequency', 'gain'],
      (n) => { n.type = 'lowpass'; });
    kept(BiquadFilterNode, 'type', (v, n, node) => {
      const at = listIndexOf(filters, `${v}`);
      if (at < 0) return;
      tellNode(node, 1, at);
      return filters[at];
    });
    // How a filter changes each frequency.
    const respond = (forward, back, rate, frequencies, loud, phase) => {
      if (loud.length !== frequencies.length || phase.length !== frequencies.length) fail('InvalidAccessError', 'the lists have different lengths');
      for (let i = 0; i < frequencies.length; i++) {
        const w = -2 * Math.PI * frequencies[i] / rate;
        const at = (list) => {
          let x = 0, y = 0;
          for (let k = 0; k < list.length; k++) {
            x += list[k] * Math.cos(w * k);
            y += list[k] * Math.sin(w * k);
          }
          return [x, y];
        };
        const { 0: a, 1: b } = at(forward);
        const { 0: c, 1: d } = at(back);
        const known = frequencies[i] >= 0 && frequencies[i] <= rate / 2;
        loud[i] = known ? Math.hypot(a, b) / Math.hypot(c, d) : NaN;
        phase[i] = known ? Math.atan2(b * c - a * d, a * c + b * d) : NaN;
      }
    };
    define(BiquadFilterNode.prototype, {
      getFrequencyResponse(frequencies, loud, phase) {
        const { rate } = need(nodes, this).context;
        const frequency = this.frequency.value * 2 ** (this.detune.value / 1200) / rate;
        const f = lent.audioDo(14, 0, 0, listIndexOf(filters, this.type), frequency, this.Q.value, this.gain.value);
        respond([f[0], f[1], f[2]], [1, f[3], f[4]], rate, frequencies, loud, phase);
      },
    });
    const IIRFilterNode = simple('IIRFilterNode', 7, '', (options) => {
      const { 0: forward, 1: back } = listMap(['feedforward', 'feedback'], (name) => {
        const list = new Float64Array(options[name]);
        if (list.length === 0 || list.length > 20) fail('NotSupportedError', 'a filter has 1 to 20 factors');
        for (let i = 0; i < list.length; i++) real(list[i]);
        return list;
      });
      let some = false;
      for (let i = 0; i < forward.length; i++) some ||= forward[i] !== 0;
      if (!some || back[0] === 0) fail('InvalidStateError', 'such a filter does nothing');
      const first = back[0];
      for (let i = 0; i < forward.length; i++) forward[i] /= first;
      for (let i = 0; i < back.length; i++) back[i] /= first;
      return { factors: [forward, back] };
    }, [], (n, options) => {
      n.factors = [new Float64Array(options.feedforward), new Float64Array(options.feedback)];
    });
    define(IIRFilterNode.prototype, {
      getFrequencyResponse(frequencies, loud, phase) {
        const n = need(nodes, this);
        respond(n.factors[0], n.factors[1], n.context.rate, frequencies, loud, phase);
      },
    });

    const AnalyserNode = simple('AnalyserNode', 8, '', plain, ['fftSize', 'maxDecibels', 'minDecibels', 'smoothingTimeConstant'],
      (n) => { n.fftSize = 2048; n.minDecibels = -100; n.maxDecibels = -30; n.smoothingTimeConstant = 0.8; });
    kept(AnalyserNode, 'fftSize', (v) => {
      v >>>= 0;
      if (v < 32 || v > 32_768 || (v & (v - 1)) !== 0) fail('IndexSizeError', 'that is no power of two from 32 to 32768');
      return v;
    });
    kept(AnalyserNode, 'minDecibels', (v, n) => ((v = real(v)) >= n.maxDecibels ? fail('IndexSizeError', 'that is above the most') : v));
    kept(AnalyserNode, 'maxDecibels', (v, n) => ((v = real(v)) <= n.minDecibels ? fail('IndexSizeError', 'that is below the least') : v));
    kept(AnalyserNode, 'smoothingTimeConstant', (v) => ((v = real(v)) < 0 || v > 1 ? fail('IndexSizeError', 'that is not from 0 to 1') : v));
    const look = (node, what, to, change) => {
      const n = need(nodes, node);
      const bytes = lent.audioLook(n.context.id, n.id, what, n.fftSize, n.smoothingTimeConstant);
      if (bytes === undefined) return;
      const values = floats(bytes);
      for (let i = 0; i < values.length && i < to.length; i++) to[i] = change === undefined ? values[i] : Math.min(255, Math.max(0, change(values[i], n)));
    };
    define(AnalyserNode.prototype, {
      get frequencyBinCount() { return need(nodes, this).fftSize / 2; },
      getFloatTimeDomainData(to) { look(this, 0, to); },
      getByteTimeDomainData(to) { look(this, 0, to, (v) => 128 * (1 + v)); },
      getFloatFrequencyData(to) { look(this, 1, to); },
      getByteFrequencyData(to) { look(this, 1, to, (v, n) => 255 * (v - n.minDecibels) / (n.maxDecibels - n.minDecibels)); },
    });

    const StereoPannerNode = simple('StereoPannerNode', 9, 'pan', two, ['pan'], (n) => strictly(n, 2, false));
    const distances = ['linear', 'inverse', 'exponential'];
    const numbers = { refDistance: 1, maxDistance: 10_000, rolloffFactor: 1, coneInnerAngle: 360, coneOuterAngle: 360, coneOuterGain: 0 };
    const PannerNode = simple('PannerNode', 10, 'positionX positionY positionZ orientationX orientationY orientationZ', () => ({ mode: 1, fixed: true }),
      ['panningModel', 'positionX', 'positionY', 'positionZ', 'orientationX', 'orientationY', 'orientationZ', 'distanceModel', ...each(Object.keys(numbers))],
      (n) => {
        strictly(n, 2, false);
        assign(n, numbers);
        n.panningModel = 'equalpower';
        n.distanceModel = 'inverse';
      });
    const place = (n, node) => {
      tellNode(node, 5, listIndexOf(distances, n.distanceModel), n.refDistance, n.maxDistance, n.rolloffFactor, n.coneInnerAngle, n.coneOuterAngle, n.coneOuterGain);
    };
    for (const name of each(Object.keys(numbers))) {
      kept(PannerNode, name, (v, n, node) => {
        v = real(v);
        if (name === 'maxDistance' ? v <= 0 : v < 0 && (name === 'refDistance' || name === 'rolloffFactor')) throw new RangeError('that is too little');
        if (name === 'coneOuterGain' && (v < 0 || v > 1)) fail('InvalidStateError', 'that is not from 0 to 1');
        n[name] = v;
        place(n, node);
      });
    }
    kept(PannerNode, 'distanceModel', (v, n, node) => {
      if (listIndexOf(distances, `${v}`) < 0) return;
      n.distanceModel = `${v}`;
      place(n, node);
    });
    // Both sound the same here.
    kept(PannerNode, 'panningModel', (v) => (v === 'equalpower' || v === 'HRTF' ? v : undefined));
    define(PannerNode.prototype, {
      setPosition(x, y, z) { this.positionX.value = x; this.positionY.value = y; this.positionZ.value = z; },
      setOrientation(x, y, z) { this.orientationX.value = x; this.orientationY.value = y; this.orientationZ.value = z; },
    });

    const DynamicsCompressorNode = simple('DynamicsCompressorNode', 11, 'threshold knee ratio attack release', () => ({ mode: 1, fixed: true }),
      ['attack', 'knee', 'ratio', 'release', 'threshold'], (n) => strictly(n, 2, false));
    define(DynamicsCompressorNode.prototype, {
      get reduction() { const n = need(nodes, this); return lent.audioDo(10, n.context.id, n.id); },
    });
    const DelayNode = simple('DelayNode', 12, 'delayTime', (options) => {
      const most = real(options?.maxDelayTime ?? 1);
      if (most <= 0 || most >= 180) fail('NotSupportedError', 'a delay is longer than 0 and shorter than three minutes');
      return { most };
    }, ['delayTime']);

    const ConvolverNode = simple('ConvolverNode', 13, '', two, [], (n, options, node) => {
      strictly(n, 2, false);
      n.sound = null;
      n.normalize = !options?.disableNormalization;
      if (options?.buffer) node.buffer = options.buffer;
    });
    define(ConvolverNode.prototype, {
      get buffer() { return need(nodes, this).sound; },
      set buffer(v) {
        const n = need(nodes, this);
        const b = v === null ? { arrays: [], count: 1, rate: n.context.rate } : need(buffers, v);
        if ((b.count !== 1 && b.count !== 2 && b.count !== 4) || b.rate !== n.context.rate) fail('NotSupportedError', 'that is no response for this context');
        if (!lent.audioData(2, n.context.id, n.id, b.arrays ?? b.id, n.normalize ? 0 : 1)) fail('NotSupportedError', 'the response is too long');
        n.sound = v;
      },
    });
    kept(ConvolverNode, 'normalize', (v) => !!v);
    const WaveShaperNode = simple('WaveShaperNode', 14, '', plain, ['curve', 'oversample'], (n) => { n.curve = null; n.oversample = 'none'; });
    kept(WaveShaperNode, 'curve', (v, n) => {
      const curve = v === null ? null : new Float32Array(v);
      if (curve !== null && curve.length < 2) fail('InvalidStateError', 'a curve has two values at least');
      if (!lent.audioData(3, n.context.id, n.id, curve === null ? [] : [curve], 0)) noRoom();
      return curve;
    });
    kept(WaveShaperNode, 'oversample', (v) => (v === 'none' || v === '2x' || v === '4x' ? v : undefined));
    const howMany = (v = 6) => {
      v >>>= 0;
      if (v === 0 || v > 32) fail('IndexSizeError', 'there are 1 to 32');
      return v;
    };
    const ChannelSplitterNode = simple('ChannelSplitterNode', 15, '', (options) => {
      const outputs = howMany(options?.numberOfOutputs);
      return { outputs, count: outputs, mode: 2, meaning: 1 };
    }, [], (n) => strictly(n, n.count, true));
    const ChannelMergerNode = simple('ChannelMergerNode', 16, '', (options) => ({ inputs: howMany(options?.numberOfInputs), count: 1, mode: 2 }), [],
      (n) => strictly(n, 1, true));

    // ----- contexts -----

    const later = (c, state, settled) => native.task(() => {
      if (c.over && state !== 'closed') return settled?.();
      const is = c.state !== state;
      c.state = state;
      settled?.();
      if (is) dispatch(c.object, new Event('statechange'), true);
    });
    // Lets it run if script wants it to and the user has done something.
    const run = (c) => {
      if (c.offline || c.over || c.runs || c.paused) return;
      const started = lent.audioDo(6, c.id, 0, 1);
      if (started === false) return;
      if (started === null) {
        c.last ??= 0;
        c.over = true;
        open.delete(c.id);
        worklets.close(c);
        for (const pending of each(listSplice(c.waiting, 0))) {
          pending.reject(new DOMException('the audio renderer could not start', 'OperationError'));
        }
        later(c, 'closed');
        return;
      }
      c.runs = true;
      later(c, 'running', () => {
        for (const pending of each(listSplice(c.waiting, 0))) pending.resolve();
      });
    };
    const prepare = (object, rate, channels, frames) => {
      const id = lent.audioOpen(rate, channels, frames, object);
      if (id === 0) fail('NotSupportedError', 'there are too many contexts, or none like this');
      const c = {
        object, id, rate, state: 'suspended', offline: frames > 0, frames, runs: false, paused: false, over: false,
        waiting: [], playing: new Map(), listener: null, destination: null, done: null,
      };
      contexts.set(object, c);
      const destination = new AudioDestinationNode(only);
      const n = { context: c, owner: object, id: 0, inputs: 1, outputs: 0, count: channels, mode: 2, meaning: 0, fixed: false, params: {}, most: channels };
      strictly(n, channels, frames > 0);
      nodes.set(destination, n);
      c.destination = destination;
      if (frames === 0) open.set(id, c);
      return c;
    };
    class BaseAudioContext extends EventTarget {
      constructor(key) { guardHeir(key); super(); }
      get audioWorklet() { return worklets.get(need(contexts, this)); }
      get destination() { return need(contexts, this).destination; }
      get sampleRate() { return need(contexts, this).rate; }
      get currentTime() {
        const c = need(contexts, this);
        return c.over ? c.last : c.last = lent.audioDo(9, c.id);
      }
      get listener() {
        const c = need(contexts, this);
        if (c.listener === null) {
          const listener = new AudioListener(only);
          setUp(listener, this, 1, { inputs: 0, outputs: 0, fixed: true });
          c.listener = listener;
        }
        return c.listener;
      }
      get state() { return need(contexts, this).state; }
      createBuffer(numberOfChannels, length, sampleRate) { return new AudioBuffer({ numberOfChannels, length, sampleRate }); }
      createPeriodicWave(real, imag, options) {
        return new PeriodicWave(this, { real, imag, disableNormalization: options?.disableNormalization });
      }
      createDelay(maxDelayTime = 1) { return new DelayNode(this, { maxDelayTime }); }
      createIIRFilter(feedforward, feedback) { return new IIRFilterNode(this, { feedforward, feedback }); }
      createChannelSplitter(numberOfOutputs = 6) { return new ChannelSplitterNode(this, { numberOfOutputs }); }
      createChannelMerger(numberOfInputs = 6) { return new ChannelMergerNode(this, { numberOfInputs }); }
      decodeAudioData(buffer, done, failed) {
        const result = Promise.withResolvers();
        try {
          const c = need(contexts, this);
          done = typeof done === 'function' ? forLater(done) : undefined;
          failed = typeof failed === 'function' ? forLater(failed) : undefined;
          const id = lent.audioDecode(buffer, c.rate);
          if (id === undefined) throw new TypeError('that is no ArrayBuffer');
          if (id === 0) fail('EncodingError', 'too much is being decoded');
          decodings.set(id, { result, done, failed, rate: c.rate });
        } catch (e) {
          result.reject(e);
        }
        return result.promise;
      }
    }
    defineHandlers([BaseAudioContext.prototype], ['statechange']);
    for (const { 0: name, 1: cls } of each([
      ['createGain', GainNode], ['createBufferSource', AudioBufferSourceNode], ['createOscillator', OscillatorNode], ['createConstantSource', ConstantSourceNode],
      ['createBiquadFilter', BiquadFilterNode], ['createAnalyser', AnalyserNode], ['createStereoPanner', StereoPannerNode], ['createPanner', PannerNode],
      ['createDynamicsCompressor', DynamicsCompressorNode], ['createConvolver', ConvolverNode], ['createWaveShaper', WaveShaperNode],
    ])) define(BaseAudioContext.prototype, { [name]() { return new cls(this); } });
    tag(BaseAudioContext);

    const live = (object) => {
      const c = need(contexts, object);
      if (c.over) fail('InvalidStateError', 'the context is closed');
      return c;
    };
    const worklets = workletInterfaces(AudioNode, setUp, settle, paramOf, params, live, fail);
    class AudioContext extends BaseAudioContext {
      constructor(options) {
        super(heir);
        run(prepare(this, options?.sampleRate === undefined ? 48_000 : real(options.sampleRate), 2, 0));
      }
      get baseLatency() { return 1024 / need(contexts, this).rate; }
      get outputLatency() { return need(contexts, this).runs ? 4096 / need(contexts, this).rate : 0; }
      getOutputTimestamp() {
        const contextTime = Math.max(0, this.currentTime - this.outputLatency);
        return { contextTime, performanceTime: native.now() };
      }
      createMediaElementSource(mediaElement) { return new MediaElementAudioSourceNode(this, { mediaElement }); }
      createMediaStreamDestination() { return new MediaStreamAudioDestinationNode(this); }
      createMediaStreamSource(mediaStream) { return new MediaStreamAudioSourceNode(this, { mediaStream }); }
      createMediaStreamTrackSource(mediaStreamTrack) { return new MediaStreamTrackAudioSourceNode(this, { mediaStreamTrack }); }
      async resume() {
        const c = live(this);
        c.paused = false;
        if (c.runs && c.state === 'running') return;
        const pending = Promise.withResolvers();
        listPush(c.waiting, pending);
        run(c);
        // One that is about to run tells these as well.
        await pending.promise;
      }
      async suspend() {
        const c = live(this);
        c.paused = true;
        c.runs = false;
        lent.audioDo(6, c.id, 0, 0);
        const { promise, resolve } = Promise.withResolvers();
        later(c, 'suspended', resolve);
        await promise;
      }
      async close() {
        const c = live(this);
        c.last = lent.audioDo(9, c.id);
        c.over = true;
        worklets.close(c);
        for (const pending of each(listSplice(c.waiting, 0))) {
          pending.reject(new DOMException('the context is closed', 'InvalidStateError'));
        }
        lent.audioDo(7, c.id);
        open.delete(c.id);
        const { promise, resolve } = Promise.withResolvers();
        later(c, 'closed', resolve);
        await promise;
      }
    }
    tag(AudioContext);
    const OfflineAudioCompletionEvent = eventClass('OfflineAudioCompletionEvent', Event, { renderedBuffer: null });
    class OfflineAudioContext extends BaseAudioContext {
      constructor(channels, length, rate) {
        super(heir);
        if (typeof channels === 'object' && channels !== null) ({ numberOfChannels: channels = 1, length, sampleRate: rate } = channels);
        channels >>>= 0;
        length >>>= 0;
        if (channels === 0 || channels > 32 || length === 0) fail('NotSupportedError', 'there are no such contexts');
        prepare(this, real(rate), channels, length);
      }
      get length() { return need(contexts, this).frames; }
      async startRendering() {
        const c = need(contexts, this);
        if (c.done !== null) fail('InvalidStateError', 'it has been started before');
        if (!lent.audioDo(8, c.id)) noRoom();
        c.done = Promise.withResolvers();
        open.set(c.id, c);
        later(c, 'running');
        return await c.done.promise;
      }
      async resume() { fail('InvalidStateError', 'it cannot be stopped'); }
      async suspend() { fail('NotSupportedError', 'it cannot be stopped'); }
    }
    defineHandlers([OfflineAudioContext.prototype], ['complete']);
    tag(OfflineAudioContext);

    // See `deliver` in audio/mod.rs.
    internals.audioNews = (id, what, a, b) => {
      if (what === 4 || what === 5) {
        const c = open.get(id);
        if (c === undefined) return;
        open.delete(id);
        c.over = true;
        worklets.close(c);
        if (what === 4 && c.scope) {
          for (const pair of each(c.scope.nodes)) {
            const node = pair[1].deref();
            if (node) dispatch(node, new Event('processorerror'), true);
          }
        }
        const reason = what === 4 ? 'audio worklet failed' : 'cannot start rendering';
        later(c, 'closed', () => c.done.reject(new DOMException(reason, 'OperationError')));
        return;
      }
      if (what >= 2) {
        const waits = decodings.get(id);
        if (waits === undefined) return;
        decodings.delete(id);
        if (what === 2) {
          const buffer = bufferOf({ arrays: null, id, length: b, count: a, rate: waits.rate });
          waits.result.resolve(buffer);
          waits.done?.(buffer);
        } else {
          const error = new DOMException('the sound cannot be decoded', 'EncodingError');
          waits.result.reject(error);
          waits.failed?.(error);
        }
        return;
      }
      const c = open.get(id);
      if (c === undefined) return;
      if (what === 0) {
        for (const number of each(a)) {
          const node = c.playing.get(number);
          c.playing.delete(number);
          if (node !== undefined) dispatch(node, new Event('ended'), true);
        }
        return;
      }
      open.delete(id);
      const arrays = listMap(a, floats);
      const buffer = bufferOf({ arrays, id: 0, length: c.frames, count: arrays.length, rate: c.rate });
      later(c, 'closed', () => {
        c.over = true;
        worklets.close(c);
        c.last = c.frames / c.rate;
        c.done.resolve(buffer);
        dispatch(c.object, new OfflineAudioCompletionEvent('complete', { renderedBuffer: buffer }), true);
      });
    };
    return {
      ...worklets.classes, BaseAudioContext, AudioContext, webkitAudioContext: AudioContext, OfflineAudioContext, webkitOfflineAudioContext: OfflineAudioContext, AudioBuffer,
      AudioNode, AudioParam, AudioDestinationNode, AudioListener, AudioScheduledSourceNode, AudioBufferSourceNode, OscillatorNode, ConstantSourceNode,
      PeriodicWave, GainNode, BiquadFilterNode, IIRFilterNode, AnalyserNode, StereoPannerNode, PannerNode, DynamicsCompressorNode, DelayNode, ConvolverNode,
      WaveShaperNode, ChannelSplitterNode, ChannelMergerNode, MediaElementAudioSourceNode,
      MediaStreamAudioSourceNode, MediaStreamAudioDestinationNode, MediaStreamTrackAudioSourceNode, OfflineAudioCompletionEvent,
    };
  });
