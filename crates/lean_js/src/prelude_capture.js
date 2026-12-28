
  // ===== prelude_capture.js: camera, microphone, and tracks of any origin, see capture.rs =====

  const { setInterval: captureTimer, clearInterval: stopCaptureTimer } = window;
  section('CanvasCaptureMediaStreamTrack MediaStream MediaStreamTrack MediaStreamTrackEvent MediaDevices MediaDeviceInfo InputDeviceInfo OverconstrainedError', () => {
    const lent = rare(12);
    // What is known of the objects of a page: none of it is on them.
    const tracks = new WeakMap(), streams = new WeakMap(), devices = new WeakMap(), errors = new WeakMap();
    const need = (map, object) => map.get(object) ?? guard(object);
    // Tracks that are not over, by number, and those who wait for a list of devices.
    const live = new Map(), asked = new Map();
    const fire = (object, type) => { dispatch(object, new Event(type), true); };
    const newId = newUuid;
    const denied = (why) => new DOMException(why, 'NotAllowedError');
    // The most that a camera is asked for.
    const MOST = { width: 1920, height: 1080, frameRate: 30 };

    class OverconstrainedError extends DOMException {
      constructor(constraint, message = '') {
        super(message, 'OverconstrainedError');
        errors.set(this, `${constraint}`);
      }
      get constraint() { return need(errors, this); }
    }
    tag(OverconstrainedError);

    // ----- what a page would like -----

    // Nothing, also where a page has given all objects something.
    const NONE = create(null);
    const NUMBERS = ['width', 'height', 'frameRate', 'aspectRatio', 'sampleRate', 'sampleSize', 'channelCount', 'latency'];
    const FLAGS = ['echoCancellation', 'noiseSuppression', 'autoGainControl'];
    const TEXTS = ['deviceId', 'groupId', 'facingMode'];
    // Read once, in order: { name: { exact, ideal, min, max } }, and a copy of it for the page.
    const wishOf = (given) => {
      const wish = create(null);
      if (given === true) return wish;
      if (typeof given !== 'object' && typeof given !== 'function' || given === null) throw new TypeError('the constraints have to be true or an object');
      const part = (v, read) => {
        if (v === undefined || v === null) return undefined;
        if (typeof v !== 'object' || isArray(v)) return { __proto__: null, ideal: read(v) };
        const { exact, ideal, min, max } = v, out = create(null);
        if (exact !== undefined) out.exact = read(exact);
        if (ideal !== undefined) out.ideal = read(ideal);
        if (min !== undefined) out.min = read(min);
        if (max !== undefined) out.max = read(max);
        return out;
      };
      const number = (v) => {
        v = +v;
        if (v - v !== 0) throw new TypeError('the number is not finite');
        return v;
      };
      // Of a list the first one that is there counts, and only the first is looked for.
      const text = (v) => (isArray(v) ? `${v[0] ?? ''}` : `${v}`);
      const add = (names, read) => {
        for (const name of each(names)) {
          const value = part(given[name], read);
          if (value !== undefined) wish[name] = value;
        }
      };
      add(NUMBERS, number);
      add(FLAGS, (v) => !!v);
      add(TEXTS, text);
      return wish;
    };
    const shown = (wish) => {
      const out = {};
      for (const name in wish) out[name] = { ...wish[name] };
      return out;
    };
    const pick = (wish, name, fallback) => {
      const { exact, ideal, min = 0, max = Infinity } = wish[name] ?? NONE;
      if (exact > MOST[name] || min > MOST[name] || min > max || exact < 1 || max < 1) throw new OverconstrainedError(name, 'no camera can do that');
      return exact ?? Math.min(Math.max(ideal ?? fallback ?? 0, min), max, MOST[name]);
    };
    // Width, height and pictures in a second; 0 is whatever comes.
    const shapeOf = (wish) => {
      const width = pick(wish, 'width'), height = pick(wish, 'height'), rate = pick(wish, 'frameRate', MOST.frameRate);
      if (width === 0 && height === 0) return [640, 480, rate];
      const wide = width >= 1000 || height >= 700 ? 16 / 9 : 4 / 3;
      return [Math.round(width || height * wide), Math.round(height || width / wide), rate];
    };
    const wants = (wish, name) => wish[name]?.exact ?? wish[name]?.ideal ?? true;
    // What is shared of the screen keeps its shape; the page says how large it may be at most.
    const screenShape = (wish) => {
      const side = (name) => Math.round(pick(wish, name) || Math.min(wish[name]?.max ?? 0, 4096));
      return [side('width'), side('height'), pick(wish, 'frameRate', MOST.frameRate)];
    };
    const openTrack = (sound, wish, screen = false) => {
      if (wish.facingMode?.exact !== undefined && wish.facingMode.exact !== 'user') throw new OverconstrainedError('facingMode', 'there is no such camera');
      const { exact, ideal = '' } = wish.deviceId ?? NONE;
      const { 0: width, 1: height, 2: rate } = sound ? [0, 0, 0] : screen ? screenShape(wish) : shapeOf(wish);
      const clean = wants(wish, 'echoCancellation');
      const { promise, resolve, reject } = Promise.withResolvers();
      const id = lent.trackOpen(sound, exact ?? ideal, exact !== undefined, width, height, rate, clean, screen);
      if (id === 0) throw new DOMException('too much is on', 'NotReadableError');
      const settings = sound
        ? { echoCancellation: clean, noiseSuppression: clean, autoGainControl: clean, sampleRate: 48000, sampleSize: 16, channelCount: 1, latency: 0.01 }
        : screen ? { width: 0, height: 0, frameRate: rate, aspectRatio: 1, displaySurface: 'monitor', logicalSurface: true, cursor: 'always' }
          : { width, height, frameRate: rate, aspectRatio: width / height };
      live.set(id, { __proto__: null, id, name: newId(), sound, label: '', settings: setPrototypeOf(settings, null), wish, state: 'live', enabled: true, muted: false, hint: '', object: null, resolve, reject });
      return ownPromise(promise);
    };

    // ----- tracks -----

    class MediaStreamTrack extends EventTarget {
      constructor(key) {
        guard(key);
        super();
      }
      get kind() { return need(tracks, this).sound ? 'audio' : 'video'; }
      get id() { return need(tracks, this).name; }
      get label() { return need(tracks, this).label; }
      get enabled() { return need(tracks, this).enabled; }
      set enabled(v) {
        const t = need(tracks, this);
        t.enabled = !!v;
        if (t.state === 'live') lent.trackEnable(t.id, t.enabled);
      }
      get muted() { return need(tracks, this).muted; }
      get readyState() { return need(tracks, this).state; }
      get contentHint() { return need(tracks, this).hint; }
      set contentHint(v) {
        const t = need(tracks, this);
        v = `${v}`;
        if (v === '' || listIndexOf(t.sound ? ['speech', 'speech-recognition', 'music'] : ['motion', 'detail', 'text'], v) >= 0) t.hint = v;
      }
      clone() {
        const t = need(tracks, this);
        const id = t.state === 'live' ? lent.trackCopy(t.id) : 0;
        const copy = made({ __proto__: null, ...t, over: undefined, id, name: newId(), settings: t.destination ? t.settings : { __proto__: null, ...t.settings }, state: id === 0 ? 'ended' : 'live', object: null });
        if (id !== 0 && !t.enabled) lent.trackEnable(id, false);
        return copy.object;
      }
      stop() {
        const t = need(tracks, this);
        if (t.state === 'live') finish(t, false);
      }
      getSettings() { return { ...need(tracks, this).settings }; }
      getConstraints() { return shown(need(tracks, this).wish); }
      getCapabilities() {
        const { sound, settings } = need(tracks, this), { deviceId, groupId } = settings;
        if (deviceId === undefined) return {};
        if (sound) {
          const both = () => [true, false];
          return {
            deviceId, groupId, echoCancellation: both(), noiseSuppression: both(), autoGainControl: both(), channelCount: { min: 1, max: 1 },
            sampleRate: { min: 48000, max: 48000 }, sampleSize: { min: 16, max: 16 }, latency: { min: 0.01, max: 0.01 },
          };
        }
        const upTo = (max) => ({ min: 1, max });
        return {
          deviceId, groupId, width: upTo(MOST.width), height: upTo(MOST.height), frameRate: upTo(MOST.frameRate), aspectRatio: { min: 1 / 1080, max: 1920 },
          facingMode: [], resizeMode: ['none', 'crop-and-scale'],
        };
      }
      async applyConstraints(constraints) {
        const t = need(tracks, this);
        const wish = wishOf(constraints ?? true);
        if (t.state !== 'live') return;
        const { deviceId } = wish;
        if (deviceId?.exact !== undefined && deviceId.exact !== t.settings.deviceId) throw new OverconstrainedError('deviceId', 'a track stays with its device');
        if (!t.sound) {
          const isScreen = t.settings.displaySurface !== undefined;
          const { 0: width, 1: height, 2: rate } = isScreen ? [0, 0, pick(wish, 'frameRate', MOST.frameRate)] : shapeOf(wish);
          lent.trackShape(t.id, width, height, rate);
          assign(t.settings, isScreen ? { frameRate: rate } : { width, height, frameRate: rate, aspectRatio: width / height });
        }
        t.wish = wish;
      }
    }
    const cloneTrack = MediaStreamTrack.prototype.clone;
    tag(MediaStreamTrack);
    defineHandlers([MediaStreamTrack.prototype], ['ended', 'mute', 'unmute']);
    class CanvasCaptureMediaStreamTrack extends MediaStreamTrack {
      get canvas() { return need(tracks, this).source.canvas; }
      requestFrame() { need(tracks, this).source.frame(); }
    }
    tag(CanvasCaptureMediaStreamTrack);
    const made = (t) => {
      t.object = new MediaStreamTrack(only);
      if (t.source) setPrototypeOf(t.object, CanvasCaptureMediaStreamTrack.prototype);
      if (t.source && t.id) t.source.copies.add(t);
      tracks.set(t.object, t);
      if (t.id !== 0) live.set(t.id, t);
      return t;
    };
    // `told`: not by the page itself.
    const finish = (t, told) => {
      if (t.state !== 'live') return;
      t.state = 'ended';
      live.delete(t.id);
      if (t.source && t.source.copies.delete(t) && !t.source.copies.size) stopCaptureTimer(t.source.timer);
      lent.trackStop(t.id);
      if (told) fire(t.object, 'ended');
      const refs = t.over;
      t.over = undefined;
      for (const ref of each(refs ?? [])) {
        const s = ref.deref();
        if (s !== undefined) changed(s);
      }
    };
    const mute = (t, on) => {
      if (t.muted === on || t.state !== 'live') return;
      t.muted = on;
      fire(t.object, on ? 'mute' : 'unmute');
    };

    // ----- streams -----

    const isActive = (s) => {
      for (const t of each(s.tracks)) if (t.state === 'live') return true;
      return false;
    };
    // Whoever plays it takes other tracks from now on.
    const changed = (s) => {
      for (const f of each([...each(s.watchers)])) f();
      const now = isActive(s);
      if (s.active === now) return;
      s.active = now;
      native.task(() => fire(s.object, now ? 'active' : 'inactive'));
    };
    const put = (s, t) => {
      if (s.tracks.has(t)) return false;
      s.tracks.add(t);
      if (t.state === 'live') (t.over ??= new Set()).add(s.ended ??= new PrivateRef(s));
      changed(s);
      return true;
    };
    const take = (s, t) => {
      if (!s.tracks.delete(t)) return false;
      t.over?.delete(s.ended);
      changed(s);
      return true;
    };
    class MediaStream extends EventTarget {
      constructor(from) {
        super();
        const s = { __proto__: null, object: this, name: newId(), tracks: new Set(), watchers: new Set(), active: false, ended: undefined };
        streams.set(this, s);
        if (from === undefined || from === only) return;
        const known = streams.get(from);
        if (known !== undefined) for (const t of each(known.tracks)) put(s, t);
        else for (const track of each(pageSequence(from))) put(s, trackOf(track));
      }
      get id() { return need(streams, this).name; }
      get active() { return isActive(need(streams, this)); }
      getTracks() { return listOf(this); }
      getAudioTracks() { return listOf(this, true); }
      getVideoTracks() { return listOf(this, false); }
      getTrackById(id) {
        for (const t of each(need(streams, this).tracks)) if (t.name === `${id}`) return t.object;
        return null;
      }
      addTrack(track) { put(need(streams, this), trackOf(track)); }
      removeTrack(track) { take(need(streams, this), trackOf(track)); }
      clone() {
        const copy = new MediaStream();
        const s = need(streams, copy);
        for (const t of each(need(streams, this).tracks)) put(s, tracks.get(apply(cloneTrack, t.object, [])));
        return copy;
      }
    }
    tag(MediaStream);
    defineHandlers([MediaStream.prototype], ['addtrack', 'removetrack', 'active', 'inactive']);
    const trackOf = (track) => {
      const t = tracks.get(track);
      if (t === undefined) throw new TypeError('this is no MediaStreamTrack');
      return t;
    };
    const listOf = (stream, sound) => {
      const out = [];
      for (const t of each(need(streams, stream).tracks)) if (sound === undefined || t.sound === sound) listPush(out, t.object);
      return out;
    };
    const MediaStreamTrackEvent = eventClass('MediaStreamTrackEvent', Event, { track: null });

    // For prelude_media.js: the player of an element gets the tracks of a stream, until it is given back.
    internals.streamOf = (object) => {
      const s = streams.get(object);
      if (s === undefined) return undefined;
      return {
        attach(player) {
          const say = () => {
            const ids = [];
            for (const t of each(s.tracks)) if (t.state === 'live') listPush(ids, t.id);
            lent.trackPlay(player, ids);
          };
          s.watchers.add(say);
          say();
          return { detach: () => { s.watchers.delete(say); } };
        },
      };
    };
    // For prelude_audio.js and prelude_calls.js.
    internals.tracks = {
      sweep() {
        for (const { 1: t } of each(live)) {
          if (t.over === undefined) continue;
          for (const ref of each(t.over)) if (ref.deref() === undefined) t.over.delete(ref);
        }
      },
      generated(sound, source) {
        const id = lent.trackGenerated(sound);
        if (!id) throw new DOMException('cannot create another track', 'NotSupportedError');
        const settings = sound ? { __proto__: null, sampleRate: 48000, channelCount: 1 } : { __proto__: null, frameRate: source.rate };
        return made({ __proto__: null, id, name: newId(), sound, label: '', settings, source, wish: create(null),
          state: 'live', enabled: true, muted: false, hint: '', object: null });
      },
      canvas(canvas, rate = 30) {
        rate = +rate;
        if (rate - rate !== 0) throw new TypeError('a finite frame rate is required');
        if (rate < 0) throw new DOMException('negative frame rate', 'NotSupportedError');
        rate = Math.min(rate, 60);
        canvas2d().capture(canvas, 0);
        const source = { __proto__: null, canvas, rate, copies: new Set(), timer: 0, last: 0, frame() {
          for (const t of each(source.copies)) {
            const revision = canvas2d().capture(canvas, t.id, source.last);
            if (typeof revision === 'number') source.last = revision;
            const muted = revision === false;
            if (t.muted !== muted) {
              for (const copy of each([...each(source.copies)])) mute(copy, muted);
            }
            break;
          }
        } };
        const t = internals.tracks.generated(false, source);
        try {
          if (rate) source.timer = captureTimer(source.frame, Math.min(2147483647, Math.ceil(1000 / rate)));
          return internals.tracks.stream(undefined, [t]);
        } catch (error) {
          finish(t, false);
          throw error;
        }
      },
      of: (object) => tracks.get(object),
      firstSound(stream) {
        for (const t of each(need(streams, stream).tracks)) if (t.sound) return t;
        return undefined;
      },
      details: (object) => streams.get(object),
      isStream: (object) => streams.has(object),
      nameOf: (object) => streams.get(object)?.name,
      make: (id, sound, label) => made({
        __proto__: null, id, name: newId(), sound, label, settings: create(null), wish: create(null), state: 'live', enabled: true, muted: false, hint: '', object: null,
      }),
      stream(name, list) {
        const stream = new MediaStream();
        const s = streams.get(stream);
        if (name !== undefined) s.name = name;
        for (const t of each(list)) put(s, t);
        return stream;
      },
      // As the other side says, so the page hears of it.
      put(stream, t) { if (put(streams.get(stream), t)) dispatch(stream, new MediaStreamTrackEvent('addtrack', { track: t.object }), true); },
      take(stream, t) { if (take(streams.get(stream), t)) dispatch(stream, new MediaStreamTrackEvent('removetrack', { track: t.object }), true); },
      mute, finish,
    };

    // ----- devices -----

    class MediaDeviceInfo {
      constructor(key) { guardHeir(key); }
      get deviceId() { return need(devices, this).id; }
      get kind() { return need(devices, this).kind; }
      get label() { return need(devices, this).label; }
      get groupId() { return need(devices, this).group; }
      toJSON() {
        const { id, kind, label, group } = need(devices, this);
        return { deviceId: id, kind, label, groupId: group };
      }
    }
    tag(MediaDeviceInfo);
    class InputDeviceInfo extends MediaDeviceInfo {
      constructor(key) {
        guard(key);
        super(heir);
      }
      getCapabilities() {
        const { id, kind, group } = need(devices, this);
        if (id === '') return {};
        const more = kind === 'audioinput' ? { channelCount: { min: 1, max: 1 }, sampleRate: { min: 48000, max: 48000 } }
          : { width: { min: 1, max: MOST.width }, height: { min: 1, max: MOST.height }, frameRate: { min: 1, max: MOST.frameRate } };
        return { deviceId: id, groupId: group, ...more };
      }
    }
    tag(InputDeviceInfo);
    const openAll = async (sound, pictures) => {
      const waiting = [];
      const opened = [];
      try {
        if (sound !== null) listPush(waiting, openTrack(true, sound));
        if (pictures !== null) listPush(waiting, openTrack(false, pictures));
      } catch (e) {
        for (const one of each(waiting)) whenSettled(one, (t) => finish(t, false), () => {});
        throw e;
      }
      let failure;
      for (const one of each(waiting)) {
        try {
          listPush(opened, await one);
        } catch (e) {
          failure ??= { e };
        }
      }
      if (failure !== undefined) {
        for (const t of each(opened)) finish(t, false);
        throw failure.e;
      }
      return internals.tracks.stream(undefined, opened);
    };
    class MediaDevices extends EventTarget {
      constructor(key) {
        guard(key);
        super();
      }
      async enumerateDevices() {
        const { promise, resolve } = Promise.withResolvers();
        const number = lent.trackDevices();
        if (number === 0) return [];
        asked.set(number, resolve);
        const all = await ownPromise(promise);
        const list = [];
        for (let i = 0; i + 3 < all.length; i += 4) {
          const info = new InputDeviceInfo(only);
          devices.set(info, { kind: all[i], id: all[i + 1], label: all[i + 2], group: all[i + 3] });
          listPush(list, info);
        }
        return list;
      }
      getSupportedConstraints() {
        const out = {};
        for (const name of each([...each(NUMBERS), ...each(FLAGS), ...each(TEXTS)])) out[name] = true;
        return out;
      }
      async getDisplayMedia(options) {
        const { video = true } = options ?? NONE;
        if (video === false) throw new TypeError('there is no sharing without pictures');
        const wish = wishOf(video);
        for (const name in wish) if (wish[name].exact !== undefined || wish[name].min !== undefined) throw new TypeError('the user chooses, and not the page');
        // Sound of the system is never among it, as a page has to expect.
        if (await permissions().ask(15) === null) throw denied('the user or the site does not allow it');
        return internals.tracks.stream(undefined, [await openTrack(false, wish, true)]);
      }
      async getUserMedia(constraints) {
        const { audio = false, video = false } = constraints ?? NONE;
        const sound = audio === false ? null : wishOf(audio), pictures = video === false ? null : wishOf(video);
        if (sound === null && pictures === null) throw new TypeError('neither audio nor video is asked for');
        const answer = await permissions().ask(14, sound !== null, pictures !== null);
        if (answer === null) throw denied('the user or the site does not allow it');
        return openAll(sound, pictures);
      }
    }
    internals.getUserMedia = MediaDevices.prototype.getUserMedia;
    tag(MediaDevices);
    defineHandlers([MediaDevices.prototype], ['devicechange']);

    // ----- news -----

    const why = (name) => (name === 'OverconstrainedError' ? new OverconstrainedError('deviceId', 'there is no such device')
      : new DOMException(name === 'NotFoundError' ? 'there is no such device' : name === 'NotAllowedError' ? 'the user or the system does not allow it' : 'the device cannot be used now', name));
    // By the numbers in capture.rs.
    internals.trackNews = (id, what, numbers, texts) => {
      if (what >= 6) return internals.recordNews(id, what, numbers, texts);
      if (what === 3) {
        const done = asked.get(id);
        asked.delete(id);
        return done?.(texts);
      }
      const t = live.get(id);
      if (t === undefined) return;
      const { resolve, reject } = t;
      switch (what) {
        case 0:
          t.resolve = t.reject = undefined;
          t.label = texts[0];
          assign(t.settings, { deviceId: texts[1], groupId: texts[2] });
          made(t);
          return resolve?.(t);
        case 1:
          live.delete(id);
          lent.trackStop(id);
          return reject?.(why(texts[0]));
        case 2: return finish(t, true);
        case 4: return mute(t, numbers[0] === 1);
        case 5: assign(t.settings, { width: numbers[0], height: numbers[1], aspectRatio: numbers[0] / numbers[1] });
      }
    };
    return {
      CanvasCaptureMediaStreamTrack, MediaStream, MediaStreamTrack, MediaStreamTrackEvent, MediaDevices, MediaDeviceInfo, InputDeviceInfo, OverconstrainedError,
      mediaDevices: new MediaDevices(only),
    };
  });
