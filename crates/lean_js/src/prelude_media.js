
  // ===== prelude_media.js: pictures, audio and video, what plays =====

  // Goes by the section on media elements of the HTML standard. The host has
  // the player: it is told what to do and says what has happened, see `media.rs`.
  const makeMedia = () => {
    // ----- pictures -----

    // `<img>` -> what script waits for, while the host loads the picture or
    // afterwards. Those under way are kept, as their events are still to come.
    const pictures = new WeakMap();
    const coming = new Set();
    const LOADING = 1;
    const BROKEN = 3;
    // 0 if nobody knows.
    const pictureState = (image) => {
      // One that is at hand counts as loaded before its event has come.
      return rare(8).player(0, image) || pictures.get(image)?.state || 0;
    };
    const awaitPicture = (image) => {
      for (const { no } of each(pictures.get(image)?.waiting ?? [])) no(badPicture());
      const entry = { state: LOADING, waiting: [] };
      pictures.set(image, entry);
      coming.add(image);
      return entry;
    };
    const badPicture = () => new DOMException('the picture cannot be decoded', 'EncodingError');
    const decodePicture = (image) => new Promise((yes, no) => {
      const state = pictureState(image);
      const asks = ownAttr(image, 'src') || ownAttr(image, 'srcset') || state !== 0;
      // A document that nobody shows loads nothing.
      if (state === BROKEN || !asks || image.ownerDocument.defaultView === null) no(badPicture());
      else if (state !== LOADING) yes();
      else {
        let entry = pictures.get(image);
        if (entry?.state !== LOADING) {
          // One of the markup.
          rare(8).player(0, image, true);
          entry = awaitPicture(image);
        }
        listPush(entry.waiting, { yes, no });
      }
    });
    // From the host: whether it loads what script has set.
    const pictureAsked = (image, taken) => {
      if (taken) return void awaitPicture(image);
      for (const { no } of each(pictures.get(image)?.waiting ?? [])) no(badPicture());
      pictures.delete(image);
      coming.delete(image);
    };
    const pictureDone = (image, loaded) => {
      const entry = pictures.get(image);
      if (entry !== undefined) {
        entry.state = loaded ? 2 : BROKEN;
        for (const { yes, no } of each(listSplice(entry.waiting, 0))) if (loaded) yes(); else no(badPicture());
        coming.delete(image);
      }
      dispatch(image, new Event(loaded ? 'load' : 'error'), true);
    };

    // ----- the element -----

    const { 0: EMPTY, 1: IDLE, 2: LOADS, 3: NO_SOURCE } = [0, 1, 2, 3];
    const { 0: CLOSE, 1: PLAY, 2: PAUSE, 3: SEEK, 4: RATE, 5: VOLUME, 6: FILM } = [6, 7, 8, 9, 10, 11, 14];
    const states = new WeakMap();
    // Those that play or load, which go on when script has lost them.
    const busy = new Set();
    // `untouched`: whether what the markup asks for is loaded.
    const stateOf = (el, untouched = true) => {
      let s = states.get(el);
      if (s === undefined) {
        if (native.nodeKind(el) !== 1 || !/^(?:audio|video)$/.test(el.localName)) throw new TypeError('Illegal invocation');
        s = {
          turn: 0, network: EMPTY, ready: 0, id: 0, error: null, src: '', object: null,
          paused: true, plays: false, autoplaying: true, ended: false, seeking: false, selecting: false, position: 0,
          startAt: 0, duration: NaN, rate: 1, defaultRate: 1, pitch: true, volume: 1,
          muted: ownAttr(el, 'muted') !== null, width: 0, height: 0, buffered: [], seekable: null, played: [],
          promises: [], due: new Set(), hasData: false, feed: null, stream: null, source: null, ticked: -Infinity, inside: false,
        };
        states.set(el, s);
        if (untouched && (ownAttr(el, 'src') !== null || firstSource(el.firstElementChild) !== null)) select(el, s);
      }
      return s;
    };
    const tell = (s, what, ...args) => { if (s.id !== 0) rare(8).player(what, s.id, ...each(args)); };
    const close = (s) => {
      const { feed } = s;
      s.stream?.detach();
      s.stream = null;
      tell(s, CLOSE);
      s.id = 0;
      s.feed = null;
      feed?.detach();
    };
    const hold = (el, s) => {
      const loads = s.selecting || (s.network === LOADS && s.ready < 4 && s.feed === null);
      const held = loads || s.seeking || (!s.paused && !s.ended && s.error === null);
      if (held) busy.add(el);
      else busy.delete(el);
      const plays = held && !s.paused;
      if (s.plays !== plays) rare(8).playing(el, s.plays = plays);
    };

    // Tasks of the element; those that wait are dropped when it loads again.
    const queue = (s, f) => {
      const { turn } = s;
      native.task(() => { if (s.turn === turn) f(); });
    };
    const send = (el, type) => dispatch(el, new Event(type), true);
    const event = (el, s, type) => queue(s, () => send(el, type));
    // Settles what `play()` has returned so far, in a task after `before`.
    const settlePlays = (s, error, before) => {
      const plays = { list: listSplice(s.promises, 0), error };
      s.due.add(plays);
      queue(s, () => {
        before?.();
        finish(s, plays);
      });
    };
    const finish = (s, plays) => {
      s.due.delete(plays);
      for (const { yes, no } of each(listSplice(plays.list, 0))) if (plays.error) no(plays.error); else yes();
    };
    const aborted = (why) => new DOMException(`play() was interrupted by ${why}`, 'AbortError');
    const unplayable = () => new DOMException('the element has no source that can be played', 'NotSupportedError');

    // ----- choosing the source -----

    const firstSource = (n) => {
      while (n !== null && n.localName !== 'source') n = n.nextElementSibling;
      return n;
    };
    const select = (el, s) => {
      s.network = NO_SOURCE;
      s.selecting = true;
      hold(el, s);
      const { turn } = s;
      (async () => {
        await undefined;
        if (s.turn !== turn) return;
        s.selecting = false;
        const src = ownAttr(el, 'src');
        const first = firstSource(el.firstElementChild);
        s.source = null;
        if (s.object === null && src === null && first === null) {
          s.network = EMPTY;
          return hold(el, s);
        }
        s.network = LOADS;
        event(el, s, 'loadstart');
        if (s.object === null && src === null) trySources(el, s, first);
        else {
          const url = s.object !== null ? '' : src === '' ? null : native.resolve(src);
          if (url === null || !open(el, s, url, '')) unsupported(el, s);
        }
        hold(el, s);
      })();
    };
    const open = (el, s, url, type) => {
      s.src = url;
      const preload = ownAttr(el, 'autoplay') !== null || !s.paused ? 2 : ['none', 'metadata', 'auto'].indexOf(el.preload);
      s.preload = preload;
      // Only a page that has made a `MediaSource` has `feedOf`.
      const feed = internals.feedOf?.(s.object ?? objectUrls.get(beforeHash(url)));
      // Nor `streamOf` one without a `MediaStream`.
      const stream = s.object === null ? undefined : internals.streamOf?.(s.object);
      if (stream !== undefined) {
        s.id = rare(8).player(1, el, '', '', 2, undefined, false, true);
      } else if (feed !== undefined) {
        if (!feed.isFree()) return false;
        s.id = rare(8).player(1, el, url, type, 2, undefined, true);
      } else {
        const blob = s.object === null ? undefined : internals.blobBytes(s.object);
        s.id = rare(8).player(1, el, url, type || (s.object?.type ?? ''), preload, blob);
      }
      if (s.id === 0) return false;
      if (stream !== undefined) s.stream = stream.attach(s.id);
      else if (feed !== undefined) {
        s.feed = feed;
        feed.attach(el, s);
      }
      if (s.rate !== 1 || !s.pitch) tell(s, RATE, s.rate, s.pitch);
      if (s.muted || s.volume !== 1) tell(s, VOLUME, s.muted ? 0 : s.volume);
      s.tap?.(s.id);
      if (s.watchers?.size > 0) tell(s, FILM);
      if (!s.paused) tell(s, PLAY);
      return true;
    };
    const trySources = (el, s, n) => {
      for (; n !== null; n = firstSource(n.nextElementSibling)) {
        s.source = n;
        const query = ownAttr(n, 'media');
        if (query && !rare(8).media(query)) continue;
        const src = ownAttr(n, 'src');
        const type = ownAttr(n, 'type') ?? '';
        const url = src ? native.resolve(src) : null;
        if (url !== null && (type === '' || rare(8).player(2, type) > 0) && open(el, s, url, type)) return;
        const failed = n;
        queue(s, () => send(failed, 'error'));
      }
      // Until script adds one.
      s.network = NO_SOURCE;
      settlePlays(s, unplayable());
    };
    const unsupported = (el, s, message = 'the source cannot be played') => {
      close(s);
      settlePlays(s, unplayable(), () => {
        s.error = as('MediaError', { code: 4, message });
        s.network = NO_SOURCE;
        hold(el, s);
        send(el, 'error');
      });
    };
    const load = (el, s) => {
      s.turn++;
      for (const plays of each(s.due)) finish(s, plays);
      const { network } = s;
      if (network === LOADS || network === IDLE) event(el, s, 'abort');
      close(s);
      if (network !== EMPTY) {
        event(el, s, 'emptied');
        if (!s.paused) {
          s.paused = true;
          finish(s, { list: listSplice(s.promises, 0), error: aborted('a new load') });
        }
        if (s.position !== 0) event(el, s, 'timeupdate');
        if (!Number.isNaN(s.duration)) event(el, s, 'durationchange');
      }
      if (s.rate !== s.defaultRate) event(el, s, 'ratechange');
      Object.assign(s, {
        ready: 0, error: null, seeking: false, ended: false, position: 0, startAt: 0, duration: NaN,
        rate: s.defaultRate, autoplaying: true, hasData: false, width: 0, height: 0, buffered: [],
        seekable: null, played: [],
      });
      select(el, s);
    };

    // ----- playing -----

    const notifyPlaying = (el, s) => settlePlays(s, null, () => send(el, 'playing'));
    const begin = (el, s) => {
      s.paused = false;
      s.inside = el.isConnected;
      event(el, s, 'play');
    };
    const start = (el, s) => {
      if (s.network === EMPTY) select(el, s);
      else if (s.network === NO_SOURCE && s.source !== null && !s.selecting) {
        const next = firstSource(s.source.nextElementSibling);
        if (next !== null) {
          s.network = LOADS;
          trySources(el, s, next);
        } else settlePlays(s, unplayable());
      }
      if (s.ended) seek(el, s, 0);
      if (s.paused) {
        begin(el, s);
        if (s.ready >= 3) notifyPlaying(el, s);
        else event(el, s, 'waiting');
        tell(s, PLAY);
      } else if (s.ready >= 3) settlePlays(s, null);
      s.autoplaying = false;
      hold(el, s);
    };
    const stop = (el, s) => {
      s.autoplaying = false;
      if (s.paused) return;
      s.paused = true;
      settlePlays(s, aborted('pause()'), () => {
        send(el, 'timeupdate');
        send(el, 'pause');
      });
      tell(s, PAUSE);
      hold(el, s);
    };
    const seek = (el, s, time) => {
      if (s.ready === 0) {
        s.startAt = time;
        return;
      }
      s.ended = false;
      s.seeking = true;
      if (time > s.duration) time = s.duration;
      time = Math.max(0, time);
      s.position = time;
      s.feed?.position?.(time);
      s.ticked = -Infinity;
      event(el, s, 'seeking');
      tell(s, SEEK, time);
      hold(el, s);
    };
    const become = (el, s, ready) => {
      const before = s.ready;
      if (ready === before || s.id === 0) return;
      s.ready = ready;
      if (before === 0) event(el, s, 'loadedmetadata');
      if (before < 2 && ready >= 2 && !s.hasData) {
        s.hasData = true;
        event(el, s, 'loadeddata');
      }
      if (before >= 3 && ready < 3) {
        if (!s.paused && !s.ended) {
          event(el, s, 'timeupdate');
          event(el, s, 'waiting');
        }
        return;
      }
      if (before < 3 && ready >= 3) {
        event(el, s, 'canplay');
        if (!s.paused) notifyPlaying(el, s);
      }
      if (ready < 4) return;
      autoplay(el, s);
      event(el, s, 'canplaythrough');
    };
    const autoplay = (el, s) => {
      if (s.ready >= 4 && s.id !== 0 && s.autoplaying && s.paused && ownAttr(el, 'autoplay') !== null && rare(8).player(3, el, s.muted || s.volume === 0)) {
        s.autoplaying = false;
        begin(el, s);
        notifyPlaying(el, s);
        tell(s, PLAY);
        hold(el, s);
      }
    };
    const duration = (el, s, value) => {
      if (Object.is(value, s.duration)) return;
      s.duration = value;
      event(el, s, 'durationchange');
      if (s.position > value) seek(el, s, value);
    };
    const size = (el, s, width, height) => {
      if (width === s.width && height === s.height) return;
      [s.width, s.height] = each([width, height]);
      event(el, s, 'resize');
    };
    const pairs = (list) => {
      const out = [];
      for (let i = 0; i + 1 < list.length; i += 2) listPush(out, [list[i], list[i + 1]]);
      return out;
    };
    // By the numbers in `media_update`.
    const updates = [
      function metadata(el, s, seconds, width, height) {
        if (s.feed !== null) seconds = s.feed.duration(seconds);
        duration(el, s, seconds);
        size(el, s, width, height);
        become(el, s, Math.max(1, s.ready));
        if (s.startAt > 0) seek(el, s, s.startAt);
        s.startAt = 0;
      },
      become,
      function time(el, s, at) {
        if (s.seeking || s.ready === 0) return;
        if (!s.paused && at > s.position) {
          const last = listFind(s.played, (r) => r[0] <= s.position && r[1] >= s.position);
          if (last === undefined) listPush(s.played, [s.position, at]);
          else last[1] = Math.max(last[1], at);
        }
        s.position = at;
        if (s.inside && !el.isConnected) {
          s.inside = false;
          return stop(el, s);
        }
        const now = native.now();
        if (now - s.ticked < 250) return;
        s.ticked = now;
        s.feed?.position?.(at);
        event(el, s, 'timeupdate');
      },
      // That of a `MediaSource` is known here first.
      (el, s, value) => { if (s.feed === null) duration(el, s, value); },
      size,
      function buffered(el, s, ...list) {
        s.buffered = pairs(list);
        event(el, s, 'progress');
      },
      function seekable(el, s, ...list) { s.seekable = pairs(list); },
      function network(el, s, what) {
        if (what === 2) return event(el, s, 'stalled');
        const next = what === 0 ? IDLE : LOADS;
        if (next === s.network) return;
        s.network = next;
        if (next === IDLE) event(el, s, 'suspend');
      },
      function seeked(el, s, at) {
        if (!s.seeking) return;
        s.position = at;
        s.feed?.position?.(at);
        s.seeking = false;
        event(el, s, 'timeupdate');
        event(el, s, 'seeked');
      },
      function ended(el, s) {
        if (s.ended || s.seeking || s.ready === 0) return;
        if (Number.isFinite(s.duration)) updates[2](el, s, s.duration);
        if (ownAttr(el, 'loop') !== null) return seek(el, s, 0);
        s.ended = true;
        // A seek is not to make it go on.
        tell(s, PAUSE);
        event(el, s, 'timeupdate');
        queue(s, () => {
          if (!s.ended) return;
          if (!s.paused) {
            s.paused = true;
            send(el, 'pause');
            finish(s, { list: listSplice(s.promises, 0), error: aborted('the end') });
          }
          send(el, 'ended');
        });
      },
      function error(el, s, code, message) {
        if (s.ready === 0) {
          close(s);
          if (s.source === null) return unsupported(el, s, message);
          const failed = s.source;
          queue(s, () => send(failed, 'error'));
          return trySources(el, s, firstSource(failed.nextElementSibling));
        }
        close(s);
        s.error = as('MediaError', { code, message });
        if (s.promises.length) settlePlays(s, unplayable());
        s.network = IDLE;
        event(el, s, 'error');
      },
      // Another picture, for those who have asked for it. They hear of it before the page
      // is drawn.
      function film(el, s, mediaTime, width, height, presentedFrames) {
        const presentationTime = native.now();
        nextFrame ??= native.part(4).nextFrame;
        nextFrame((now) => {
          const { watchers } = s;
          s.watchers = undefined;
          s.watching = watchers;
          for (const { 0: id, 1: f } of each(watchers ?? [])) {
            if (!watchers.has(id)) continue;
            try {
              apply(f, el, [now, { presentationTime, expectedDisplayTime: now, width, height, mediaTime, presentedFrames }]);
            } catch (e) {
              native.report(e);
            }
          }
        }, () => {});
      },
    ];
    let nextFrame;
    let watched = 0;
    const frameCount = (el) => {
      checkElement(el, XHTML, 'video');
      const id = stateOf(el).id;
      return id ? rare(8).player(15, id) ?? 0 : 0;
    };
    const videoMembers = {
      getVideoPlaybackQuality() {
        // The player reports presented pictures. It has no separate error counts.
        return makeRecord('VideoPlaybackQuality', {
          creationTime: native.now(), totalVideoFrames: frameCount(this), droppedVideoFrames: 0, corruptedVideoFrames: 0,
        });
      },
      requestPictureInPicture() { return small().enter(this); },
      requestVideoFrameCallback(callback) {
        const s = stateOf(this);
        callback = forLater(callbackArg(callback));
        s.watchers ??= new Map();
        s.watchers.set(++watched, callback);
        tell(s, FILM);
        return watched;
      },
      cancelVideoFrameCallback(id) {
        const { watchers, watching } = stateOf(this);
        watchers?.delete(id >>> 0);
        watching?.delete(id >>> 0);
      },
    };
    const volume = (el, s) => {
      event(el, s, 'volumechange');
      tell(s, VOLUME, s.muted ? 0 : s.volume);
      if (s.muted || s.volume === 0) autoplay(el, s);
      // What began without sound does not get one without the user.
      if (!s.paused && !s.muted && s.volume > 0 && !rare(8).player(3, el, false)) stop(el, s);
    };
    const finite = (v) => {
      v = Number(v);
      if (!Number.isFinite(v)) throw new TypeError('the value is not a finite number');
      return v;
    };
    const rate = (v) => {
      v = finite(v);
      if (v < 0 || v > 16) throw new DOMException('the playback rate is not supported', 'NotSupportedError');
      return v;
    };
    const ranges = (list) => {
      const at = (which) => (i) => {
        if (!(i >>> 0 < list.length)) throw new DOMException('the index is out of range', 'IndexSizeError');
        return list[i >>> 0][which];
      };
      return as('TimeRanges', { length: list.length, start: at(0), end: at(1) });
    };
    const members = {
      get currentSrc() { return stateOf(this).src; },
      get srcObject() { return stateOf(this).object; },
      set srcObject(v) {
        if (v !== null && v !== undefined && !internals.isBlob(v) && internals.feedOf?.(v) === undefined && internals.streamOf?.(v) === undefined) throw new TypeError('the object cannot be played');
        const s = stateOf(this, false);
        const handle = internals.sourceHandle?.(v);
        if (handle) handle.assigned = true;
        s.object = v ?? null;
        load(this, s);
      },
      get networkState() { return stateOf(this).network; },
      get readyState() { return stateOf(this).ready; },
      get error() { return stateOf(this).error; },
      get paused() { return stateOf(this).paused; },
      get ended() { return stateOf(this).ended; },
      get seeking() { return stateOf(this).seeking; },
      get duration() { return stateOf(this).duration; },
      get currentTime() {
        const s = stateOf(this);
        return s.ready === 0 ? s.startAt : s.position;
      },
      set currentTime(v) { seek(this, stateOf(this), finite(v)); },
      fastSeek(v) { seek(this, stateOf(this), finite(v)); },
      get volume() { return stateOf(this).volume; },
      set volume(v) {
        v = finite(v);
        if (v < 0 || v > 1) throw new DOMException('the volume is not between 0 and 1', 'IndexSizeError');
        const s = stateOf(this);
        if (s.volume === v) return;
        s.volume = v;
        volume(this, s);
      },
      get muted() { return stateOf(this).muted; },
      set muted(v) {
        const s = stateOf(this);
        s.muteSet = true;
        if (s.muted === !!v) return;
        s.muted = !!v;
        volume(this, s);
      },
      get playbackRate() { return stateOf(this).rate; },
      set playbackRate(v) {
        const s = stateOf(this);
        v = rate(v);
        if (s.rate === v) return;
        s.rate = v;
        event(this, s, 'ratechange');
        tell(s, RATE, v, s.pitch);
      },
      get defaultPlaybackRate() { return stateOf(this).defaultRate; },
      set defaultPlaybackRate(v) {
        const s = stateOf(this);
        v = rate(v);
        if (s.defaultRate === v) return;
        s.defaultRate = v;
        event(this, s, 'ratechange');
      },
      get preservesPitch() { return stateOf(this).pitch; },
      set preservesPitch(v) {
        const s = stateOf(this);
        s.pitch = !!v;
        tell(s, RATE, s.rate, s.pitch);
      },
      get buffered() {
        const s = stateOf(this);
        return ranges(s.feed?.buffered() ?? s.buffered);
      },
      get played() { return ranges(listSort(stateOf(this).played, (a, b) => a[0] - b[0])); },
      get seekable() {
        const s = stateOf(this);
        return ranges(s.feed?.seekable() ?? s.seekable ?? (s.ready > 0 && Number.isFinite(s.duration) ? [[0, s.duration]] : []));
      },
      get preload() {
        const v = ownAttr(this, 'preload')?.toLowerCase();
        return v === 'none' || v === 'auto' ? v : v === '' ? 'auto' : 'metadata';
      },
      set preload(v) { putAttr(this, 'preload', v); },
      canPlayType(type) { return ['', 'maybe', 'probably'][rare(8).player(2, `${type}`)]; },
      load() { load(this, stateOf(this, false)); },
      play() {
        return new Promise((yes, no) => {
          const s = stateOf(this);
          if (s.error?.code === 4) return no(unplayable());
          if (s.paused && !rare(8).player(3, this, s.muted || s.volume === 0)) {
            return no(new DOMException('play() needs a gesture of the user first', 'NotAllowedError'));
          }
          listPush(s.promises, { yes, no });
          start(this, s);
        });
      },
      pause() {
        const s = stateOf(this);
        if (s.network === EMPTY) select(this, s);
        stop(this, s);
      },
    };
    // The rest of `onHost`, by the numbers of `Call` in events.rs, from 6.
    const host = [
      pictureAsked,
      pictureDone,
      (el, change) => {
        if (!change) return load(el, stateOf(el, false));
        // Before selection the attributes themselves are the initial state.
        if (!states.has(el) && ownAttr(el, 'src') === null && firstSource(el.firstElementChild) === null) return;
        const s = stateOf(el);
        if (change === 3) {
          if (!s.muteSet && !s.muted && ownAttr(el, 'muted') !== null) {
            s.muted = true;
            volume(el, s);
          }
          return;
        }
        // A deferred player has no data to advance readyState until opened again.
        if (s.id && s.preload === 0 && s.paused && (ownAttr(el, 'autoplay') !== null || el.preload !== 'none')) {
          return load(el, s);
        }
        autoplay(el, s);
      },
      (el, what, ...args) => {
        const s = stateOf(el);
        updates[what](el, s, ...each(args));
        hold(el, s);
      },
      // By the numbers in `media_control`.
      (el, what, value) => {
        const s = stateOf(el);
        if (what === 0 && s.network === EMPTY && firstSource(el.firstElementChild) !== null) select(el, s);
        else if (what === 1) start(el, s);
        else if (what === 2) stop(el, s);
        else if (what === 3) seek(el, s, value);
        else if (what === 4) el.volume = value;
        else if (what === 5) el.muted = value;
        else if (what === 6) whenSettled(small().enter(el, value), () => {}, () => {});
      },
      (action, seekTime, seekOffset) => {
        const details = {};
        if (seekTime !== null) details.seekTime = seekTime;
        if (seekOffset !== null) details.seekOffset = seekOffset;
        return internals.sessionAction?.(action, details) ?? false;
      },
    ];
    // For prelude_audio.js: `f` gets each player of the element, `false` if another has them.
    internals.tapMedia = (el, f) => {
      const s = stateOf(el);
      if (s.tap !== undefined) return false;
      s.tap = f;
      if (s.id !== 0) f(s.id);
      return true;
    };
    // For prelude_mse.js.
    const fail = (el, s, code, message) => {
      updates[10](el, s, code, message);
      hold(el, s);
    };
    const parts = { ranges, pairs, duration, event, error: fail };
    return { host, members, videoMembers, stateOf, pictureState, decodePicture, parts };
  };
  let mediaParts;
  const media = () => (mediaParts ??= makeMedia());
  extend('HTMLMediaElement', (p) => {
    define(p, media().members);
  });
  lazy('VideoPlaybackQuality', (name) => illegal(name, null,
    'creationTime totalVideoFrames droppedVideoFrames corruptedVideoFrames'));
  extend('HTMLVideoElement', (p) => {
    define(p, media().videoMembers);
    defineHandlers([p], ['enterpictureinpicture', 'leavepictureinpicture']);
  });

  // The film in a small window of the browser, one for the page. The browser
  // says by its answer that it is over, see `hold` in prelude_more.js.
  const small = () => {
    the('PictureInPictureWindow');
    return internals.small;
  };
  section('PictureInPictureWindow PictureInPictureEvent', () => {
    let now = null;
    const sizes = new WeakMap();
    class PictureInPictureWindow extends EventTarget {
      constructor(key) {
        guard(key);
        super();
      }
      get width() { return sizes.get(this).width; }
      get height() { return sizes.get(this).height; }
    }
    defineHandlers([PictureInPictureWindow.prototype], ['resize']);
    tag(PictureInPictureWindow);
    class PictureInPictureEvent extends Event {
      #pane;
      constructor(type, init) {
        super(type, init);
        const pane = init?.pictureInPictureWindow;
        if (!sizes.has(pane)) throw new TypeError('the event has no window');
        this.#pane = pane;
      }
      get pictureInPictureWindow() { return this.#pane; }
    }
    tag(PictureInPictureEvent);
    const say = (type, { film, pane }) => native.task(() => {
      dispatch(film, new PictureInPictureEvent(type, { bubbles: true, pictureInPictureWindow: pane }), true);
    });
    const end = (entry) => {
      if (now !== entry) return;
      now = null;
      sizes.set(entry.pane, { width: 0, height: 0 });
      say('leavepictureinpicture', entry);
    };
    internals.small = {
      film: () => now?.film ?? null,
      async enter(film, ticket) {
        const { ready, width, height } = media().stateOf(film);
        if (now?.film === film) return now.pane;
        if (ready === 0 || !(width > 0 && height > 0)) throw new DOMException('the film has not been loaded', 'InvalidStateError');
        if (ownAttr(film, 'disablepictureinpicture') !== null) throw new DOMException('the element does not want that', 'InvalidStateError');
        const entry = { film, number: 0, pane: new PictureInPictureWindow(only) };
        entry.number = permissions().hold(ticket ? 19 : 9, () => end(entry), film, ticket);
        if (entry.number === 0) throw new DOMException('the user has to ask for it', 'NotAllowedError');
        sizes.set(entry.pane, { width: 400, height: Math.round(400 * height / width) });
        // The browser has only one.
        if (now !== null) end(now);
        now = entry;
        say('enterpictureinpicture', entry);
        return entry.pane;
      },
      async leave() {
        if (now === null) throw new DOMException('no film is in a small window', 'InvalidStateError');
        permissions().drop(now.number);
        rare(8).permission(10, now.number);
        end(now);
      },
    };
    return { PictureInPictureWindow, PictureInPictureEvent };
  });

  // What the host says of a type, with what sites ask for besides. Only what is
  // decoded in hardware or is easy is ever supported, so it runs well, but for
  // very many pixels.
  section('MediaCapabilities', () => {
    const positive = (v) => {
      v = Number(v);
      if (!(v > 0 && Number.isFinite(v))) throw new TypeError('a number of the configuration is not valid');
      return v;
    };
    const read = (value, kind) => {
      if (value === undefined) return null;
      const type = `${value?.contentType}`;
      if (!new RegExp(`^\\s*(?:${kind}|application)/[^\\s;,]+\\s*(?:;|$)`, 'i').test(type)) {
        throw new TypeError(`'${type}' is not a valid type`);
      }
      return type;
    };
    const known = (type, from) => (from === 'file' ? rare(8).player(2, type) === 2 : rare(8).player(13, type));
    // Whether it can be played, and whether without effort.
    const rtp = (kind, content, sending) => {
      the('RTCRtpSender');
      return internals.rtpSupports(kind, apply(toLowerCase, apply(trimText, apply(split, content, [';', 1])[0], []), []), sending);
    };
    const judge = (config, sending = false) => {
      const from = `${config?.type}`;
      if (!['file', 'media-source', 'webrtc'].includes(from)) throw new TypeError(`'${from}' is not a valid type of decoding`);
      const { video, audio } = config;
      const { 0: film, 1: sound } = [read(video, 'video'), read(audio, 'audio')];
      if (film === null && sound === null) throw new TypeError('the configuration has neither video nor audio');
      const call = from === 'webrtc';
      let { 0: good, 1: easy } = [(config.keySystemConfiguration ?? null) === null, true];
      if (film !== null) {
        const { 0: width, 1: height, 2: rate } = [positive(video.width), positive(video.height), positive(video.framerate)];
        const area = width * height;
        good &&= width <= 8192 && height <= 8192 && area <= 4096 * 2304 && rate <= 240
          && (video.hdrMetadataType ?? null) === null
          && (video.colorGamut ?? 'srgb') === 'srgb' && (video.transferFunction ?? 'srgb') === 'srgb'
          && (call ? rtp('video', film, sending) : known(film, from));
        if (call) {
          good &&= Number.isInteger(width) && Number.isInteger(height) && rate <= 120;
          // VideoToolbox accepts even sides from 32 to 4096 (lean_sys::encode).
          if (sending) good &&= listEvery([width, height], n => n >= 32 && n <= 4096 && n % 2 === 0);
          easy = area * rate <= 1920 * 1080 * 60;
        } else easy = area * rate <= 3840 * 2160 * 30;
      }
      if (sound !== null) good &&= call ? rtp('audio', sound, sending)
        && [1, 2].includes(Number(audio.channels ?? 2))
        && [8000, 12000, 16000, 24000, 48000].includes(Number(audio.samplerate ?? 48000)) : known(sound, from);
      const software = call && film !== null && /^\s*video\/vp8\b/i.test(film);
      return [good, good && easy, good && easy && !software];
    };
    class MediaCapabilities {
      constructor(key) { guard(key); }
      async decodingInfo(configuration) {
        const { 0: supported, 1: smooth, 2: powerEfficient } = judge(configuration);
        return { supported, smooth, powerEfficient, keySystemAccess: null, configuration };
      }
      async encodingInfo(configuration) {
        if (configuration?.type === 'webrtc') {
          const { 0: supported, 1: smooth, 2: powerEfficient } = judge(configuration, true);
          return { supported, smooth, powerEfficient, configuration };
        }
        const { video, audio } = configuration ?? {};
        if (read(video, 'video') === null && read(audio, 'audio') === null) {
          throw new TypeError('the configuration has neither video nor audio');
        }
        return { supported: false, smooth: false, powerEfficient: false, configuration };
      }
    }
    tag(MediaCapabilities);
    return { MediaCapabilities, mediaCapabilities: new MediaCapabilities(only) };
  });

  section('MediaError MediaSession MediaMetadata', () => {
    const MediaError = illegal('MediaError');
    constants(MediaError, '- MEDIA_ERR_ABORTED MEDIA_ERR_NETWORK MEDIA_ERR_DECODE MEDIA_ERR_SRC_NOT_SUPPORTED');
    let session = null;
    let told = true;
    let shown = null;
    let state = 'none';
    let position = null;
    const handlers = new Map();
    const tell = () => {
      if (!told) return;
      told = false;
      native.task(() => {
        told = true;
        const { title = '', artist = '', album = '', artwork = [] } = shown ?? {};
        rare(8).player(4, title, artist, album, listFlatMap(artwork, (a) => [a.src, a.sizes, a.type]),
          ['none', 'paused', 'playing'].indexOf(state), [...each(handlers.keys())], position ?? []);
      });
    };
    class MediaMetadata {
      #title; #artist; #album; #artwork;
      constructor(init) {
        this.#title = `${init?.title ?? ''}`;
        this.#artist = `${init?.artist ?? ''}`;
        this.#album = `${init?.album ?? ''}`;
        this.artwork = init?.artwork ?? [];
      }
      get title() { return this.#title; }
      set title(v) { this.#title = `${v}`; this.#changed(); }
      get artist() { return this.#artist; }
      set artist(v) { this.#artist = `${v}`; this.#changed(); }
      get album() { return this.#album; }
      set album(v) { this.#album = `${v}`; this.#changed(); }
      get artwork() { return this.#artwork; }
      set artwork(v) {
        this.#artwork = freeze(listMap([...each(v)], (a) => {
          const src = native.resolve(`${a.src}`);
          if (src === null) throw new TypeError(`'${a.src}' is not a valid URL`);
          return freeze({ src, sizes: `${a.sizes ?? ''}`, type: `${a.type ?? ''}` });
        }));
        this.#changed();
      }
      #changed() { if (shown === this) tell(); }
    }
    tag(MediaMetadata);
    const actions = ['play', 'pause', 'stop', 'seekbackward', 'seekforward', 'seekto', 'previoustrack', 'nexttrack', 'skipad'];
    class MediaSession {
      constructor(key) { guard(key); }
      get metadata() { return shown; }
      set metadata(v) {
        if (v !== null && !(v instanceof MediaMetadata)) throw new TypeError('the value is not a MediaMetadata');
        shown = v;
        tell();
      }
      get playbackState() { return state; }
      set playbackState(v) {
        if (!['none', 'paused', 'playing'].includes(`${v}`)) return;
        state = `${v}`;
        tell();
      }
      setActionHandler(action, handler) {
        action = `${action}`;
        if (!actions.includes(action)) throw new TypeError(`'${action}' is not a valid action`);
        if (handler === null || handler === undefined) handlers.delete(action);
        else handlers.set(action, callbackArg(handler));
        tell();
      }
      setPositionState(v) {
        if (v?.duration === undefined) position = null;
        else {
          const { 0: duration, 1: rate, 2: at } = [Number(v.duration), Number(v.playbackRate ?? 1), Number(v.position ?? 0)];
          if (!(duration >= 0 && at >= 0 && at <= duration) || rate === 0 || !Number.isFinite(rate)) {
            throw new TypeError('the position is not valid');
          }
          position = [duration, rate, at];
        }
        tell();
      }
    }
    tag(MediaSession);
    session = new MediaSession(only);
    internals.sessionAction = (action, details) => {
      const handler = handlers.get(action);
      handler?.({ action, ...details });
      return handler !== undefined;
    };
    return { MediaError, MediaSession, MediaMetadata, mediaSession: session };
  });
