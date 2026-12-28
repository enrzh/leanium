
  // Desktop without motion sensors. The first listener receives one unavailable
  // reading. Script-created events still carry their supplied measurements.
  const desktopEvents = () => {
    const number = (v) => {
      if (v == null) return null;
      const n = +v;
      if (!Number.isFinite(n)) throw new InvocationError('Expected a finite reading');
      return n;
    };
    class DeviceOrientationEvent extends Event {
      #a; #b; #g; #absolute;
      constructor(type, init = undefined) {
        need(arguments, 1); super(type, init);
        this.#a = number(init?.alpha); this.#b = number(init?.beta);
        this.#g = number(init?.gamma); this.#absolute = !!init?.absolute;
      }
      get alpha() { return this.#a; }
      get beta() { return this.#b; }
      get gamma() { return this.#g; }
      get absolute() { return this.#absolute; }
    }
    const acceleration = (v) => v == null ? null : freeze({ x: number(v.x), y: number(v.y), z: number(v.z) });
    class DeviceMotionEvent extends Event {
      #a; #gravity; #rotation; #interval;
      constructor(type, init = undefined) {
        need(arguments, 1); super(type, init);
        this.#a = acceleration(init?.acceleration);
        this.#gravity = acceleration(init?.accelerationIncludingGravity);
        const r = init?.rotationRate;
        this.#rotation = r == null ? null : freeze({ alpha: number(r.alpha), beta: number(r.beta), gamma: number(r.gamma) });
        this.#interval = number(init?.interval) ?? 0;
      }
      get acceleration() { return this.#a; }
      get accelerationIncludingGravity() { return this.#gravity; }
      get rotationRate() { return this.#rotation; }
      get interval() { return this.#interval; }
    }
    tag(DeviceOrientationEvent); tag(DeviceMotionEvent);
    expose('DeviceOrientationEvent', DeviceOrientationEvent);
    expose('DeviceMotionEvent', DeviceMotionEvent);
    defineHandlers([window], ['deviceorientation', 'deviceorientationabsolute', 'devicemotion']);
    const sent = create(null);
    internals.noSensor = (type) => {
      if (sent[type]) return;
      sent[type] = true;
      setTimeout(() => dispatch(window, type === 'devicemotion' ? new DeviceMotionEvent(type)
        : new DeviceOrientationEvent(type, { absolute: type === 'deviceorientationabsolute' }), true), 0);
    };
  };

  const installPads = () => {
    const later = window.setTimeout;
    const pads = [null, null, null, null];
    const make = (cls, data) => saveRecord(create(cls.prototype), cls.name, data);
    class GamepadButton { constructor(key) { guard(key); } }
    class Gamepad { constructor(key) { guard(key); } }
    recordFields(GamepadButton, 'pressed touched value');
    recordFields(Gamepad, 'index id connected mapping timestamp axes buttons');
    const GamepadEvent = eventClass('GamepadEvent', Event, { gamepad: null });
    for (const cls of each([Gamepad, GamepadButton, GamepadEvent])) {
      tag(cls); expose(cls.name, cls);
    }
    defineHandlers([window], ['gamepadconnected', 'gamepaddisconnected']);
    let last = -Infinity;
    const poll = () => {
      const now = native.now();
      if (now - last < 4) return;
      last = now;
      const data = native.desktop(1) ?? [];
      for (let i = 0; i < 4; i++) {
        const at = i * 21;
        const connected = at < data.length;
        const old = pads[i];
        if (!connected && !old) continue;
        const gamepad = old ?? make(Gamepad, { index: i, id: 'Extended Gamepad', mapping: 'standard' });
        const state = recordOf(gamepad, 'Gamepad');
        state.connected = connected;
        state.timestamp = now;
        if (connected) {
          state.axes = freeze(listSlice(data, at, at + 4));
          state.buttons = freeze(listMap(listSlice(data, at + 4, at + 21), (value) =>
            make(GamepadButton, { value, pressed: value > 0.5, touched: value > 0 })));
        }
        pads[i] = connected ? gamepad : null;
        if (!!old !== connected) later(() => dispatch(window,
          new GamepadEvent(connected ? 'gamepadconnected' : 'gamepaddisconnected', { gamepad }), true), 0);
      }
    };
    internals.getPads = () => { poll(); return listSlice(pads); };
    let watching = false;
    internals.watchPads = () => {
      if (watching) return;
      watching = true;
      const step = () => { poll(); later(step, 100); };
      later(step, 0);
    };
  };

  const installSpeech = () => {
    const later = window.setTimeout;
    class SpeechSynthesisVoice { constructor(key) { guard(key); } }
    recordFields(SpeechSynthesisVoice, 'voiceURI name lang localService default');
    class SpeechSynthesisUtterance extends EventTarget {
      constructor(text = '') {
        super();
        this.text = `${text}`; this.lang = ''; this.voice = null;
        this.volume = this.rate = this.pitch = 1;
      }
    }
    const SpeechSynthesisEvent = eventClass('SpeechSynthesisEvent', Event,
      { utterance: null, charIndex: 0, charLength: 0, elapsedTime: 0, name: '' });
    const SpeechSynthesisErrorEvent = eventClass('SpeechSynthesisErrorEvent', SpeechSynthesisEvent, { error: '' });
    defineHandlers([SpeechSynthesisUtterance.prototype], ['start','end','error','pause','resume','mark','boundary']);
    let voices, active, paused = false, begun = 0, pending = [], serial = 0;
    const tell = (utterance, type, error = '') => {
      const init = { utterance, error, elapsedTime: Math.max(0, native.now() - begun) / 1000 };
      const event = error ? new SpeechSynthesisErrorEvent(type, init) : new SpeechSynthesisEvent(type, init);
      later(() => dispatch(utterance, event, true), 0);
    };
    const next = () => {
      if (paused || active || !pending.length) return;
      const item = listShift(pending);
      const token = ++serial;
      active = item.utterance;
      begun = native.now();
      if (!native.desktop(3, item.text, item.id, item.lang, item.rate, item.pitch, item.volume)) {
        tell(active, 'error', 'not-allowed');
        active = null;
        later(next, 0);
        return;
      }
      tell(active, 'start');
      const check = () => {
        if (token !== serial) return;
        if (paused || native.desktop(4)) return later(check, 80);
        tell(active, 'end');
        active = null;
        next();
      };
      later(check, 100);
    };
    class SpeechSynthesis extends EventTarget {
      constructor(key) { guard(key); super(); }
      get speaking() { return !!active; }
      get pending() { return pending.length > 0; }
      get paused() { return paused; }
      getVoices() {
        if (!voices?.length) {
          const list = native.desktop(2) ?? [];
          voices = [];
          for (let i = 0; i < list.length; i += 3) {
            listPush(voices, saveRecord(create(SpeechSynthesisVoice.prototype), 'SpeechSynthesisVoice',
              { voiceURI: list[i], name: list[i+1], lang: list[i+2], localService: true, default: i === 0 }));
          }
        }
        return listSlice(voices);
      }
      speak(utterance) {
        if (!(utterance instanceof SpeechSynthesisUtterance)) throw new InvocationError('Expected an utterance');
        const { text, voice, lang, rate, pitch, volume } = utterance;
        const item = { utterance, text: `${text}`, id: voice == null ? '' : recordOf(voice, 'SpeechSynthesisVoice').voiceURI,
          lang: `${lang}`, rate: +rate, pitch: +pitch, volume: +volume };
        if (pending.length >= 32 || item.text.length > 32768 || item.lang.length > 128) return tell(utterance, 'error', 'text-too-long');
        listPush(pending, item);
        next();
      }
      cancel() {
        serial++;
        if (active) { native.desktop(5); tell(active, 'error', 'interrupted'); }
        active = null;
        for (const item of each(pending)) tell(item.utterance, 'error', 'canceled');
        pending = [];
      }
      pause() {
        if (paused) return;
        paused = true;
        if (active && native.desktop(6)) tell(active, 'pause');
      }
      resume() {
        if (!paused) return;
        paused = false;
        if (active && native.desktop(7)) tell(active, 'resume');
        next();
      }
    }
    defineHandlers([SpeechSynthesis.prototype], ['voiceschanged']);
    for (const cls of each([SpeechSynthesis, SpeechSynthesisUtterance, SpeechSynthesisVoice, SpeechSynthesisEvent, SpeechSynthesisErrorEvent])) {
      tag(cls); expose(cls.name, cls);
    }
    const synthesis = new SpeechSynthesis(only);
    define(window, { get speechSynthesis() { return synthesis; } });
  };
