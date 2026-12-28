  // Inside the module worker. The implicit pipe is private. Each instance
  // receives its own transferred MessagePort, including during construction.
  const enterAudioWorklet = (make, rate, send) => {
    let frame = 0, constructing = null;
    const types = new Map(), instances = new Map(), registered = [];
    const scope = make('WorkletGlobalScope', {});
    setPrototypeOf(window, make('AudioWorkletGlobalScope', setPrototypeOf({
      get currentFrame() { return frame; },
      get currentTime() { return frame / rate; },
      get sampleRate() { return rate; },
      get renderQuantumSize() { return 128; },
      registerProcessor(name, ctor) {
        name = `${name}`;
        if (!name || types.has(name) || types.size >= 256) throw new DOMException('invalid processor name', 'NotSupportedError');
        if (typeof ctor !== 'function' || typeof ctor.prototype?.process !== 'function') throw new TypeError('missing process method');
        const descriptors = [], names = new Set();
        for (const d of each(pageSequence(ctor.parameterDescriptors ?? []))) {
          const key = `${d.name}`, limit = 3.4028234663852886e38;
          const min = Math.fround(d.minValue ?? -limit), max = Math.fround(d.maxValue ?? limit);
          const first = Math.fround(d.defaultValue ?? 0), automation = d.automationRate ?? 'a-rate';
          if (d.name === undefined || !Number.isFinite(min) || !Number.isFinite(max) ||
              (automation !== 'a-rate' && automation !== 'k-rate')) throw new TypeError('invalid parameter descriptor');
          if (names.has(key) || names.size >= 64 || !(min <= first && first <= max))
            throw new DOMException('invalid parameter range or duplicate name', 'NotSupportedError');
          names.add(key);
          listPush(descriptors, [key, first, min, max, automation === 'k-rate']);
        }
        types.set(name, { ctor, descriptors });
        listPush(registered, [name, descriptors]);
      },
    }, scope)));
    class AudioWorkletProcessor {
      #port;
      constructor() {
        if (constructing === null) throw new TypeError('Illegal constructor');
        this.#port = constructing;
        constructing = null;
      }
      get port() { return this.#port; }
    }
    tag(AudioWorkletProcessor);
    expose('AudioWorkletProcessor', AudioWorkletProcessor);
    const ready = () => send({ definitions: listSplice(registered, 0) });
    const error = (id) => {
      instances.delete(id);
      send({ error: id });
    };
    internals.audioNews = (id, at, bytes) => {
      if (id === 0) return ready();
      const p = instances.get(id);
      if (!p) return false;
      frame = at;
      try {
        const data = new Float32Array(bytes.buffer);
        let cursor = p.inputs + p.outputs + p.descriptors.length;
        const read = (size) => {
          const array = data.slice(cursor, cursor + size);
          cursor += size;
          return array;
        };
        const inputs = [], outputs = [], parameters = create(null);
        for (let i = 0; i < p.inputs; i++) {
          const channels = [];
          for (let k = 0; k < data[i]; k++) listPush(channels, read(128));
          listPush(inputs, channels);
        }
        for (let i = 0; i < p.descriptors.length; i++)
          parameters[p.descriptors[i][0]] = read(data[p.inputs + p.outputs + i]);
        const planes = [];
        for (let i = 0; i < p.outputs; i++) {
          const channels = [];
          for (let k = 0; k < data[p.inputs + i]; k++) {
            const plane = new Float32Array(128);
            listPush(channels, plane);
            listPush(planes, plane);
          }
          listPush(outputs, channels);
        }
        const active = p.object.process(inputs, outputs, parameters);
        for (const plane of each(planes)) {
          data.set(plane, cursor);
          cursor += 128;
        }
        // A transform can become active again when a source connects.
        if (!active && !p.inputs) instances.delete(id);
        return !!active;
      } catch {
        error(id);
        return false;
      }
    };
    return async (message) => {
      if (!message) return;
      const { id, url, name, options } = message.data;
      if (url !== undefined) {
        try {
          rare(6).workletMode(message.data.credentials === 'omit' ? 1 : message.data.credentials === 'include' ? 2 : 0);
          await import(url);
          ready();
        } catch { send({ failed: true }); }
        return;
      }
      try {
        const { ctor, descriptors } = types.get(name);
        constructing = message.ports[0];
        const { numberOfInputs: inputs, numberOfOutputs: outputs } = options;
        const object = new ctor(options);
        instances.set(id, { object, descriptors, inputs, outputs });
      } catch { error(id); }
      finally { constructing = null; }
    };
  };

  const workletInterfaces = (AudioNode, setUp, settle, paramOf, params, live, fail) => {
    const owners = new WeakMap(), maps = new WeakMap();
    class AudioParamMap {
      constructor(key) { guard(key); maps.set(this, new Map()); }
      get size() { return maps.get(this).size; }
      get(name) { return maps.get(this).get(`${name}`); }
      has(name) { return maps.get(this).has(`${name}`); }
      entries() { return apply(pageMapEntries, maps.get(this), []); }
      keys() { return apply(pageMapKeys, maps.get(this), []); }
      values() { return apply(pageMapValues, maps.get(this), []); }
      [Symbol.iterator]() { return this.entries(); }
      forEach(f, self) { for (const pair of each(maps.get(this))) apply(f, self, [pair[1], pair[0], this]); }
    }
    tag(AudioParamMap);
    class Worklet {
      constructor(key) { guardHeir(key); }
      async addModule(source, options) {
        const c = owners.get(this);
        if (c.over) fail('InvalidStateError', 'closed context');
        const url = native.resolve(`${typed('TrustedScriptURL', source, 'Worklet addModule')}`);
        if (url === null) fail('SyntaxError', 'invalid worklet URL');
        const w = c.scope;
        if (w.modules.has(url)) return w.modules.get(url);
        if (w.modules.size >= 128) fail('NotSupportedError', 'too many modules');
        const credentials = options?.credentials ?? 'same-origin';
        if (credentials !== 'omit' && credentials !== 'include' && credentials !== 'same-origin') throw new TypeError('invalid credentials');
        const load = async () => {
          if (c.over) fail('InvalidStateError', 'closed context');
          const result = Promise.withResolvers();
          w.pending = result;
          if (!w.worker) {
            const worker = new (the('Worker'))(url, { type: 'module', credentials }, only, c.rate);
            w.worker = worker;
            worker.onerror = (e) => {
              e.preventDefault();
              w.pending?.reject(new DOMException('worklet module failed', 'AbortError'));
              w.pending = null;
              worker.terminate();
              w.worker = null;
            };
            worker.onmessage = ({ data }) => {
              if (data.error) {
                const node = w.nodes.get(data.error)?.deref();
                if (node) dispatch(node, new Event('processorerror'), true);
                return;
              }
              if (data.failed) w.pending?.reject(new DOMException('worklet module failed', 'AbortError'));
              else {
                for (const pair of each(data.definitions)) w.types.set(pair[0], pair[1]);
                w.pending?.resolve();
              }
              w.pending = null;
            };
          } else internals.toWorker(w.worker, { url, credentials });
          await result.promise;
        };
        const promise = whenSettled(w.tail, load, load);
        w.tail = promise;
        w.modules.set(url, promise);
        return promise;
      }
    }
    tag(Worklet);
    class AudioWorklet extends Worklet {
      constructor(key, c) { guard(key); super(heir); owners.set(this, c); }
    }
    tag(AudioWorklet);
    class AudioWorkletNode extends AudioNode {
      #port; #parameters;
      constructor(owner, name, options = {}) {
        super(heir);
        const c = live(owner), w = c.scope;
        name = `${name}`;
        const desc = w?.types.get(name);
        if (!desc || !w.worker) fail('InvalidStateError', 'processor is not registered');
        const inputs = (options.numberOfInputs ?? 1) >>> 0, outputs = (options.numberOfOutputs ?? 1) >>> 0;
        if (inputs > 8 || outputs > 8 || inputs + outputs === 0 || w.last >= 256)
          fail('NotSupportedError', 'invalid worklet size');
        const counts = options.outputChannelCount;
        if (counts !== undefined && counts.length !== outputs) fail('IndexSizeError', 'wrong number of outputs');
        const factors = new Float32Array(outputs + 4 * desc.length);
        for (let i = 0; i < outputs; i++) {
          if (counts === undefined) factors[i] = inputs === 1 && outputs === 1 ? 0 : 1;
          else {
            const count = counts[i] >>> 0;
            if (!count || count > 32) fail('NotSupportedError', 'invalid channel count');
            factors[i] = count;
          }
        }
        for (let i = 0; i < desc.length; i++) {
          const d = desc[i];
          factors.set([d[1], d[2], d[3], +d[4]], outputs + i * 4);
        }
        const id = ++w.last;
        const { port1, port2 } = new (the('MessageChannel'))();
        this.#port = port1;
        const init = { numberOfInputs: inputs, numberOfOutputs: outputs, outputChannelCount: counts,
          parameterData: options.parameterData ?? {}, processorOptions: options.processorOptions };
        internals.toWorker(w.worker, { id, name, options: init }, [port2]);
        setUp(this, owner, 18, { inputs, outputs, factors, worker: internals.workerId(w.worker), processor: id });
        this.#parameters = new AudioParamMap(only);
        for (let i = 0; i < desc.length; i++) {
          const d = desc[i], param = paramOf(this, i);
          const state = params.get(param);
          state.first = d[1]; state.min = d[2]; state.max = d[3]; state.slow = d[4];
          maps.get(this.#parameters).set(d[0], param);
          if (getOwnPropertyDescriptor(init.parameterData, d[0])) param.value = init.parameterData[d[0]];
        }
        settle(this, options, []);
        w.nodes.set(id, new WeakRef(this));
      }
      get port() { return this.#port; }
      get parameters() { return this.#parameters; }
    }
    defineHandlers([AudioWorkletNode.prototype], ['processorerror']);
    tag(AudioWorkletNode);
    const get = (c) => {
      if (!secureContext) return undefined;
      c.scope ??= { object: new AudioWorklet(only, c), types: new Map(), modules: new Map(), nodes: new Map(),
        last: 0, worker: null, pending: null, tail: Promise.resolve() };
      return c.scope.object;
    };
    const close = (c) => {
      c.scope?.pending?.reject(new DOMException('closed context', 'AbortError'));
      c.scope?.worker?.terminate();
    };
    return { get, close, classes: { Worklet, AudioWorklet, AudioWorkletNode, AudioParamMap } };
  };
