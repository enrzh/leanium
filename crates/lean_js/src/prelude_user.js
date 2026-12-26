
  // ===== prelude_user.js: the screen that stays on, and where the user is =====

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
