
  // ===== MediaStream Recording. One native handle per start, including
  // while a previous stop still has its last events on the way. =====
  section('MediaRecorder BlobEvent', () => {
    the('MediaStream');
    const lent = rare(12), objects = new WeakMap(), runs = new Map();
    class BlobEvent extends Event {
      #data; #timecode;
      constructor(type, init) {
        const data = init?.data;
        the('Blob');
        if (!internals.isBlob(data)) throw new TypeError('a Blob is required');
        super(type, init);
        this.#data = data;
        this.#timecode = init.timecode === undefined ? 0 : +init.timecode;
      }
      get data() { return this.#data; }
      get timecode() { return this.#timecode; }
    }
    tag(BlobEvent);
    const ErrorWithCause = eventClass('MediaRecorderErrorEvent', Event, { error: null });
    const of = (object) => objects.get(object) ?? guard(object);
    const unsupported = () => new DOMException('unsupported recording format or tracks', 'NotSupportedError');
    const trim = (s) => apply(trimText, s, []);
    // Only the codecs we can actually put in these containers. A specific
    // AVC level cannot be promised by the automatic VideoToolbox profile.
    const format = (type) => {
      if (type === '') return 0;
      if (type.length > 256) return -1;
      const parts = apply(split, apply(toLowerCase, type, []), [';']);
      const base = trim(parts[0]);
      const allowed = base === 'audio/webm' ? 1 : base === 'audio/mp4' ? 2 : base === 'video/mp4' ? 6 : 0;
      if (!allowed || parts.length > 2) return -1;
      let flags = 0;
      if (parts.length === 2) {
        const pair = apply(split, parts[1], ['=']);
        if (pair.length !== 2 || trim(pair[0]) !== 'codecs') return -1;
        let list = trim(pair[1]);
        if (list[0] === '"' && list[list.length - 1] === '"') list = apply(cut, list, [1, -1]);
        for (const word of each(apply(split, list, [',']))) {
          const codec = trim(word);
          const bit = codec === 'opus' ? 1 : codec === 'mp4a.40.2' ? 2 : codec === 'avc1' || codec === 'h264' ? 4 : 0;
          if (!(bit & allowed) || (flags & bit)) return -1;
          flags |= bit;
        }
      } else flags = allowed === 6 ? 4 : allowed;
      if (allowed === 6 && !(flags & 4)) return -1;
      return (lent.recordCodecs() & flags) === flags ? flags : -1;
    };
    const active = (object) => {
      const r = of(object);
      if (!r.run) throw new DOMException('the recorder is inactive', 'InvalidStateError');
      return r;
    };
    const end = (run, command) => {
      const r = run.owner;
      if (r.run !== run) return;
      r.stream.watchers.delete(run.watch);
      r.run = null;
      r.type = r.requested;
      if (command !== undefined) lent.recordControl(run.id, command);
    };
    internals.recordNews = (id, what, details, bytes) => {
      const run = runs.get(id);
      if (!run) return;
      const target = run.owner.object;
      if (what < 9) {
        dispatch(target, new Event(what === 6 ? 'start' : what === 7 ? 'pause' : 'resume'), true);
        return;
      }
      const { 0: timecode, 1: why } = details;
      if (what === 10) {
        runs.delete(id);
        end(run);
        if (why) dispatch(target, new ErrorWithCause('error', { __proto__: null, error: new DOMException('recording ended', why) }), true);
      }
      const data = new (the('Blob'))(only, { __proto__: null, bytes, type: run.type });
      dispatch(target, new BlobEvent('dataavailable', { __proto__: null, data, timecode }), true);
      if (what === 10) dispatch(target, new Event('stop'), true);
    };
    class MediaRecorder extends EventTarget {
      static isTypeSupported(type) {
        if (!arguments.length) throw new TypeError('a type is required');
        return format(`${type}`) >= 0;
      }
      constructor(stream, options) {
        super();
        const s = internals.tracks.details(stream);
        if (!s) throw new TypeError('a MediaStream is required');
        const { mimeType = '', audioBitsPerSecond = 128000, videoBitsPerSecond = 2500000, bitsPerSecond } = options ?? {};
        const requested = `${mimeType}`, flags = format(requested);
        if (flags < 0) throw unsupported();
        objects.set(this, { __proto__: null, object: this, stream: s, requested, type: requested, flags, run: null,
          sound: audioBitsPerSecond >>> 0, picture: videoBitsPerSecond >>> 0,
          total: bitsPerSecond === undefined ? undefined : bitsPerSecond >>> 0 });
        const r = of(this);
        r.soundHint = r.sound;
        r.pictureHint = r.picture;
      }
      get stream() { return of(this).stream.object; }
      get state() { return of(this).run?.state ?? 'inactive'; }
      get mimeType() { return of(this).type; }
      get audioBitsPerSecond() { return of(this).sound; }
      get videoBitsPerSecond() { return of(this).picture; }
      get audioBitrateMode() { of(this); return 'variable'; }
      start(timeslice = 0xffffffff) {
        timeslice >>>= 0;
        const r = of(this), s = r.stream;
        if (r.run) throw new DOMException('already recording', 'InvalidStateError');
        let audio = 0, video = 0, stereo = false;
        for (const t of each(s.tracks)) {
          if (t.state !== 'live') continue;
          if (t.sound ? audio : video) throw unsupported();
          if (t.sound) { audio = t.id; stereo = t.settings.channelCount === 2; }
          else video = t.id;
        }
        const available = lent.recordCodecs();
        const flags = r.flags || (video ? 4 : available & 1 ? 1 : 2);
        if (!!video !== !!(flags & 4) || (!audio && (!video || (flags & 2)))) throw unsupported();
        const used = flags | (audio && video ? 2 : 0);
        if ((used & available) !== used) throw unsupported();
        const webm = used === 1;
        const type = webm ? 'audio/webm;codecs=opus' : !video ? 'audio/mp4;codecs=mp4a.40.2'
          : audio ? 'video/mp4;codecs=avc1,mp4a.40.2' : 'video/mp4;codecs=avc1';
        const sound = r.total === undefined ? r.soundHint : video ? r.total / 10 : r.total;
        r.sound = audio ? Math.min(webm ? 128000 : 160000, Math.max(16000, sound >>> 0)) : 0;
        r.picture = video ? Math.min(12000000, Math.max(64000, r.total === undefined ? r.pictureHint : r.total - r.sound)) : 0;
        const id = lent.recordStart(audio, video, webm, r.sound, r.picture, timeslice, stereo);
        if (!id) throw unsupported();
        const count = s.tracks.size;
        const run = { __proto__: null, id, type, owner: r, state: 'recording', watch: () => {
          if (s.tracks.size !== count) return end(run, 4);
          for (const t of each(s.tracks)) if (t.state === 'live') return;
          end(run, 0);
        } };
        r.run = run;
        r.type = type;
        runs.set(id, run);
        s.watchers.add(run.watch);
        for (const t of each(s.tracks)) if (t.id === video) t.source?.frame();
      }
      stop() {
        const { run } = of(this);
        if (run) end(run, 0);
      }
      pause() {
        const { run } = active(this);
        if (run.state === 'paused') return;
        run.state = 'paused';
        lent.recordControl(run.id, 1);
      }
      resume() {
        const { run } = active(this);
        if (run.state === 'recording') return;
        run.state = 'recording';
        lent.recordControl(run.id, 2);
      }
      requestData() { lent.recordControl(active(this).run.id, 3); }
    }
    tag(MediaRecorder);
    defineHandlers([MediaRecorder.prototype], ['start', 'pause', 'resume', 'dataavailable', 'error', 'stop']);
    return { MediaRecorder, BlobEvent };
  });
