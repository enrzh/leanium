
  // ===== prelude_user.js: the screen that stays on, the pointer that is held, what the user
  // hands on, and where he is =====

  // The browser keeps the pointer in place and out of sight, until the page or the user has
  // enough of it. While it does, all that the mouse does is for one element.
  const pointerLock = () => pointerLock.made ??= (() => {
    let element = null;
    let number = 0;
    const fire = (type) => native.task(() => dispatch(document, new Event(type, { bubbles: true, composed: true }), true));
    const refused = (name, text) => {
      fire('pointerlockerror');
      return new DOMException(text, name);
    };
    const enter = (target, options, resolve, reject) => {
      if (options?.unadjustedMovement) return reject(refused('NotSupportedError', 'the system tells no movement without its acceleration'));
      if (!target.isConnected || target.ownerDocument !== document) return reject(refused('WrongDocumentError', 'the element is not in this document'));
      if (target === element) {
        fire('pointerlockchange');
        return resolve();
      }
      let begun = false;
      const id = permissions().hold(12, (answer) => {
        if (answer !== null) {
          begun = true;
          (element = target, number = id);
          fire('pointerlockchange');
          return resolve();
        }
        if (!begun) return reject(refused('NotAllowedError', 'the user has to ask for it'));
        // Another element may have it by now.
        if (number !== id) return undefined;
        (element = null, number = 0);
        return fire('pointerlockchange');
      }, target);
      return id === 0 ? reject(refused('NotAllowedError', 'the user has to ask for it')) : undefined;
    };
    return {
      element: () => element,
      enter: (target, options) => new Promise((resolve, reject) => { enter(target, options, resolve, reject); }),
      leave() {
        if (element === null) return;
        permissions().drop(number);
        rare(8).permission(13, number);
        (element = null, number = 0);
        fire('pointerlockchange');
      },
    };
  })();

  // `navigator.share`: the menu of the system with the programs that take something.
  const sharing = () => sharing.made ??= (() => {
    let busy = false;
    // `[title, address, text]`, or what is wrong with it.
    const read = (data) => {
      const { files, text, title, url } = data ?? {};
      if (title === undefined && text === undefined && url === undefined && files === undefined) return 'there is nothing to share';
      if (files?.length > 0) return 'files cannot be shared';
      let address = '';
      if (url !== undefined) {
        try { address = new (the('URL'))(`${url}`, document.baseURI).href; } catch { return 'the address is not valid'; }
        if (!/^https?:/.test(address)) return 'the address is not one of the web';
      }
      return [`${title ?? ''}`.replace(/[\r\n]+/g, ' '), address, `${text ?? ''}`];
    };
    return {
      fits: (data) => typeof read(data) !== 'string',
      async share(data) {
        if (busy) throw new DOMException('something is being shared', 'InvalidStateError');
        const all = read(data);
        if (typeof all === 'string') throw new TypeError(all);
        busy = true;
        const answer = await permissions().ask(11, `${all[0]}\n${all[1]}\n${all[2]}`);
        busy = false;
        if (answer === null) throw new DOMException('the user has to ask for it', 'NotAllowedError');
        if (answer !== '+') throw new DOMException('nothing was chosen', 'AbortError');
      },
    };
  })();

  section('WakeLock WakeLockSentinel', () => {
    // Those that are held. The browser knows of one for all, by its number.
    const held = new Set();
    let number = 0;
    const release = (sentinel) => {
      if (!held.delete(sentinel)) return;
      if (held.size === 0 && number !== 0) {
        permissions().drop(number);
        rare(8).permission(6, number);
        number = 0;
      }
      native.task(() => dispatch(sentinel, new Event('release'), true));
    };
    // The browser has ended it, as the page is not in sight any more.
    const over = () => {
      number = 0;
      for (const sentinel of each([...each(held)])) release(sentinel);
    };
    class WakeLockSentinel extends EventTarget {
      constructor(key) {
        guard(key);
        super();
      }
      get type() { return 'screen'; }
      get released() { return !held.has(this); }
      async release() { release(this); }
    }
    defineHandlers([WakeLockSentinel.prototype], ['release']);
    tag(WakeLockSentinel);
    class WakeLock {
      constructor(key) { guard(key); }
      async request(type = 'screen') {
        if (`${type}` !== 'screen') throw new TypeError(`'${type}' cannot be locked`);
        if (number === 0) number = document.visibilityState === 'hidden' ? 0 : permissions().hold(5, over);
        if (number === 0) throw new DOMException('the page cannot keep the screen on', 'NotAllowedError');
        const sentinel = new WakeLockSentinel(only);
        held.add(sentinel);
        return sentinel;
      }
    }
    tag(WakeLock);
    return { WakeLock, WakeLockSentinel, wakeLock: new WakeLock(only) };
  });

  // The browser asks the user, once for each site, and finds out where he is.
  section('Geolocation GeolocationPosition GeolocationCoordinates GeolocationPositionError', () => {
    const DENIED = 1;
    const UNAVAILABLE = 2;
    const LATE = 3;
    // How long a watch waits before it looks again.
    const AGAIN = 5000;
    const facts = new WeakMap();
    const NAMES = ['latitude', 'longitude', 'accuracy', 'altitude', 'altitudeAccuracy', 'heading', 'speed'];
    class GeolocationCoordinates {
      constructor(key) { guard(key); }
      toJSON() {
        const out = {};
        for (const name of each(NAMES)) out[name] = facts.get(this)[name];
        return out;
      }
    }
    for (const name of each(NAMES)) {
      defineProperty(GeolocationCoordinates.prototype, name, { get() { return facts.get(this)[name]; }, enumerable: true, configurable: true });
    }
    tag(GeolocationCoordinates);
    class GeolocationPosition {
      constructor(key) { guard(key); }
      get coords() { return facts.get(this).coords; }
      get timestamp() { return facts.get(this).timestamp; }
      toJSON() { return { timestamp: this.timestamp, coords: this.coords.toJSON() }; }
    }
    tag(GeolocationPosition);
    class GeolocationPositionError {
      constructor(key) { guard(key); }
      get code() { return facts.get(this).code; }
      get message() { return facts.get(this).message; }
    }
    constants(GeolocationPositionError, '- PERMISSION_DENIED POSITION_UNAVAILABLE TIMEOUT');
    tag(GeolocationPositionError);

    const problem = (code) => {
      const error = new GeolocationPositionError(only);
      facts.set(error, { code, message: ['', 'the user or the site does not allow it', 'the place is not known', 'it took too long'][code] });
      return error;
    };
    // The answer has the numbers in this order and the time, with `-` for what is not known.
    const read = (answer) => {
      const parts = answer.split(' ');
      const all = {};
      for (let i = 0; i < NAMES.length; i++) all[NAMES[i]] = parts[i] === '-' ? null : Number(parts[i]);
      const coords = new GeolocationCoordinates(only);
      facts.set(coords, all);
      const position = new GeolocationPosition(only);
      facts.set(position, { coords, timestamp: Number(parts[NAMES.length]) });
      return position;
    };
    let known = null;
    const watches = new Map();
    let last = 0;
    // Looks once, and tells one of both.
    const look = (options, found, failed) => {
      const age = Number(options?.maximumAge ?? 0);
      if (known !== null && Date.now() - known.timestamp < age) {
        const position = known;
        return void native.task(() => found(position));
      }
      let over = false;
      const end = (f, value) => {
        if (over) return;
        over = true;
        clearTimeout(timer);
        f(value);
      };
      const time = Number(options?.timeout ?? Infinity);
      const timer = time < 2 ** 31 ? setTimeout(() => end(failed, problem(LATE)), Math.max(0, time)) : 0;
      whenSettled(permissions().ask(7), (answer) => {
        if (answer === null) return end(failed, problem(DENIED));
        if (answer === '') return end(failed, problem(UNAVAILABLE));
        known = read(answer);
        end(found, known);
      });
    };
    const both = (found, failed) => {
      found = forLater(callbackArg(found));
      failed = failed === undefined || failed === null ? () => {} : forLater(callbackArg(failed));
      // One that throws is no matter of ours.
      const safe = (f) => (value) => native.task(() => f(value));
      return { found: safe(found), failed: safe(failed) };
    };
    class Geolocation {
      constructor(key) { guard(key); }
      getCurrentPosition(success, error, options) {
        const { found, failed } = both(success, error);
        look(options, found, failed);
      }
      watchPosition(success, error, options) {
        const { found, failed } = both(success, error);
        const id = ++last;
        let before = '';
        const go = () => {
          if (!watches.has(id)) return;
          // Nobody looks at the page.
          if (document.visibilityState === 'hidden') return later();
          look(options, (position) => {
            if (!watches.has(id)) return;
            const { latitude, longitude, accuracy } = position.coords;
            const now = `${latitude} ${longitude} ${accuracy}`;
            if (now !== before) found(position);
            before = now;
            later();
          }, (e) => {
            if (!watches.has(id)) return;
            failed(e);
            if (e.code === DENIED) watches.delete(id);
            else later();
          });
        };
        const later = () => { watches.set(id, setTimeout(go, AGAIN)); };
        watches.set(id, 0);
        go();
        return id;
      }
      clearWatch(id) {
        clearTimeout(watches.get(id >>> 0));
        watches.delete(id >>> 0);
      }
    }
    tag(Geolocation);
    return { Geolocation, GeolocationPosition, GeolocationCoordinates, GeolocationPositionError, geolocation: new Geolocation(only) };
  });
