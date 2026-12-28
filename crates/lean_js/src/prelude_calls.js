
  // ===== prelude_calls.js: RTCPeerConnection, see calls.rs =====

  section('RTCPeerConnection webkitRTCPeerConnection RTCDataChannel RTCSessionDescription RTCIceCandidate RTCPeerConnectionIceEvent '
    + 'RTCDataChannelEvent RTCStatsReport RTCRtpSender RTCRtpReceiver RTCRtpTransceiver RTCTrackEvent', () => {
    const lent = native.part(11);
    const fail = (name, why) => { throw new DOMException(why, name); };
    const broken = (why) => new DOMException(why, 'OperationError');
    // What is known of the objects of a page: none of it is on them.
    const peers = new WeakMap(), channels = new WeakMap(), descriptions = new WeakMap(), candidates = new WeakMap(), reports = new WeakMap();
    const need = (map, object) => map.get(object) ?? guard(object);
    // Connections that have a line, by its number.
    const open = new Map();
    // The words of `lean_call::words`.
    const OFFER = 4, REMOTE = 5, ANSWER = 6, GATHER = 7, CANDIDATE = 8, CHANNEL = 9, SHUT = 11, STATS = 15, CLOSE = 16;
    const MAX_MESSAGE = 262_144, MAX_BUFFERED = 16 << 20, MAX_SERVERS = 16;
    const dictionary = (v, what) => {
      if (v === undefined || v === null) return create(null);
      if (typeof v !== 'object' && typeof v !== 'function') throw new TypeError(`${what} has to be an object`);
      return v;
    };
    const short = (v, what) => {
      v = +v;
      if (!(v >= 0 && v <= 65535)) throw new TypeError(`${what} is not between 0 and 65535`);
      return Math.floor(v);
    };
    const bytesIn = (text) => {
      let count = 0;
      for (let i = 0; i < text.length; i++) {
        const code = apply(unitAt, text, [i]);
        count += code < 0x80 ? 1 : code < 0x800 ? 2 : code >= 0xd800 && code < 0xe000 ? 2 : 3;
      }
      return count;
    };
    const fire = (object, type) => { dispatch(object, new Event(type), true); };

    // ----- descriptions and candidates -----

    const TYPES = { __proto__: null, offer: 1, answer: 1, pranswer: 1, rollback: 1 };
    const typeOf = (v) => {
      v = `${v}`;
      if (!(v in TYPES)) throw new TypeError(`'${v}' is no type of a description`);
      return v;
    };
    class RTCSessionDescription {
      constructor(init) {
        init = dictionary(init, 'a description');
        const { type, sdp = '' } = init;
        descriptions.set(this, { type: typeOf(type), sdp: `${sdp}` });
      }
      get type() { return need(descriptions, this).type; }
      get sdp() { return need(descriptions, this).sdp; }
      toJSON() {
        const { type, sdp } = need(descriptions, this);
        return { type, sdp };
      }
    }
    tag(RTCSessionDescription);
    const textOrNull = (v) => (v === undefined || v === null ? null : `${v}`);
    class RTCIceCandidate {
      constructor(init) {
        init = dictionary(init, 'a candidate');
        const { candidate = '', sdpMid, sdpMLineIndex, usernameFragment } = init;
        const known = { __proto__: null,
          candidate: `${candidate}`, mid: textOrNull(sdpMid),
          index: sdpMLineIndex === undefined || sdpMLineIndex === null ? null : short(sdpMLineIndex, 'the index'),
          fragment: textOrNull(usernameFragment),
        };
        if (known.mid === null && known.index === null) throw new TypeError('a candidate needs sdpMid or sdpMLineIndex');
        const words = listFilter(apply(split, known.candidate, [' ', 256]), (w) => w !== '');
        const after = (key) => {
          for (let i = 6; i + 1 < words.length; i++) if (words[i] === key) return words[i + 1];
          return null;
        };
        if (words.length >= 8 && begins(words[0], 'candidate:')) {
          known.parts = { __proto__: null,
            foundation: apply(cut, words[0], [10]), component: words[1] === '1' ? 'rtp' : 'rtcp', protocol: apply(toLowerCase, words[2], []), priority: +words[3] >>> 0,
            address: words[4], port: +words[5] >>> 0, type: after('typ'), tcpType: after('tcptype'), relatedAddress: after('raddr'),
            relatedPort: after('rport') === null ? null : +after('rport') >>> 0,
          };
          known.fragment ??= after('ufrag');
        }
        candidates.set(this, known);
      }
      get candidate() { return need(candidates, this).candidate; }
      get sdpMid() { return need(candidates, this).mid; }
      get sdpMLineIndex() { return need(candidates, this).index; }
      get usernameFragment() { return need(candidates, this).fragment; }
      get foundation() { return need(candidates, this).parts?.foundation ?? null; }
      get component() { return need(candidates, this).parts?.component ?? null; }
      get priority() { return need(candidates, this).parts?.priority ?? null; }
      get address() { return need(candidates, this).parts?.address ?? null; }
      get protocol() { return need(candidates, this).parts?.protocol ?? null; }
      get port() { return need(candidates, this).parts?.port ?? null; }
      get type() { return need(candidates, this).parts?.type ?? null; }
      get tcpType() { return need(candidates, this).parts?.tcpType ?? null; }
      get relatedAddress() { return need(candidates, this).parts?.relatedAddress ?? null; }
      get relatedPort() { return need(candidates, this).parts?.relatedPort ?? null; }
      toJSON() {
        const c = need(candidates, this);
        return { candidate: c.candidate, sdpMid: c.mid, sdpMLineIndex: c.index, usernameFragment: c.fragment };
      }
    }
    tag(RTCIceCandidate);
    const RTCPeerConnectionIceEvent = eventClass('RTCPeerConnectionIceEvent', Event, { candidate: null, url: null });
    const RTCDataChannelEvent = eventClass('RTCDataChannelEvent', Event, { channel: null });

    // The first line of a description that starts like this, without that.
    const lineOf = (text, start) => {
      const at = apply(indexOf, text, [`\n${start}`]);
      if (at < 0) return null;
      const from = at + 1 + start.length, end = apply(indexOf, text, ['\n', from]);
      return apply(trimText, apply(cut, text, [from, end < 0 ? text.length : end]), []);
    };
    // What this side has said, with the ways that are known by now.
    const shown = (p, d) => {
      if (d === null) return null;
      if (d.made !== undefined && d.ways === p.ways.length && d.whole === (p.gathering === 'complete')) return d.made;
      d.ways = p.ways.length;
      d.whole = p.gathering === 'complete';
      let { sdp } = d;
      if (d.ways > 0 || d.whole) {
        let added = '';
        for (const way of each(p.ways)) added += `a=${way}\r\n`;
        if (d.whole) added += 'a=end-of-candidates\r\n';
        // Candidates belong to the BUNDLE tag, even after a rejected first section.
        const tag = p.mid === null ? -1 : apply(indexOf, sdp, [`\na=mid:${p.mid}\r\n`]);
        const first = tag < 0 ? apply(indexOf, sdp, ['\nm=']) : tag;
        const second = first < 0 ? -1 : apply(indexOf, sdp, ['\nm=', first + 1]);
        sdp = second < 0 ? sdp + added : apply(cut, sdp, [0, second + 1]) + added + apply(cut, sdp, [second + 1]);
      }
      return d.made = new RTCSessionDescription({ type: d.type, sdp });
    };
    const taken = (d) => (d === null ? null : d.made ??= new RTCSessionDescription(d));

    // ----- numbers -----

    class RTCStatsReport {
      constructor(key) { guard(key); }
      get size() { return need(reports, this).size; }
      get(id) { return need(reports, this).get(`${id}`); }
      has(id) { return need(reports, this).has(`${id}`); }
      forEach(f, self) { for (const { 0: id, 1: value } of each(need(reports, this))) apply(f, self, [value, id, this]); }
      keys() { return apply(pageMapKeys, need(reports, this), []); }
      values() { return apply(pageMapValues, need(reports, this), []); }
      entries() { return apply(pageMapEntries, need(reports, this), []); }
    }
    defineProperty(RTCStatsReport.prototype, iterator, { value: RTCStatsReport.prototype.entries, writable: true, configurable: true });
    tag(RTCStatsReport);
    const reportOf = (p, seen) => {
      const all = new Map(), timestamp = timeOrigin + native.now();
      const add = (id, type, more) => { all.set(id, { id, timestamp, type, ...more }); };
      const { bytesSent = 0, bytesReceived = 0, currentRoundTripTime, availableOutgoingBitrate } = seen;
      const isUp = p.ice === 'connected' || p.ice === 'completed';
      add('P', 'peer-connection', { dataChannelsOpened: p.opened, dataChannelsClosed: p.ended });
      if (p.id !== 0) {
        add('T', 'transport', { bytesSent, bytesReceived, dtlsState: isUp ? 'connected' : 'new', iceState: p.ice, selectedCandidatePairId: isUp ? 'CP' : undefined });
        if (isUp) {
          add('CP', 'candidate-pair', {
            transportId: 'T', state: 'succeeded', nominated: true, bytesSent, bytesReceived, currentRoundTripTime, availableOutgoingBitrate,
          });
        }
      }
      for (const { 0: number, 1: c } of each(p.channels)) {
        add(`D${number}`, 'data-channel', {
          label: c.label, protocol: c.protocol, dataChannelIdentifier: c.stream ?? undefined, state: c.state,
          messagesSent: c.sent, bytesSent: c.sentBytes, messagesReceived: c.received, bytesReceived: c.receivedBytes,
        });
      }
      for (const way of each(['O', 'I'])) {
        const list = way === 'O' ? seen.sent : seen.received;
        for (const { mid, rid, ...numbers } of each(list ?? [])) {
          const l = byMid(p, mid);
          if (l === undefined) continue;
          const track = way === 'O' ? l.track : l.given;
          add(`${way}${mid}${rid}`, way === 'O' ? 'outbound-rtp' : 'inbound-rtp', { kind: l.kind, mediaType: l.kind, mid, rid: rid === '' ? undefined : rid, trackIdentifier: track?.name, transportId: 'T', ...numbers });
        }
      }
      const report = new RTCStatsReport(only);
      reports.set(report, all);
      return report;
    };

    // ----- data channels -----

    class RTCDataChannel extends EventTarget {
      constructor(key) {
        guard(key);
        super();
      }
      get label() { return need(channels, this).label; }
      get ordered() { return need(channels, this).ordered; }
      get maxPacketLifeTime() { return need(channels, this).lifetime; }
      get maxRetransmits() { return need(channels, this).again; }
      get protocol() { return need(channels, this).protocol; }
      get negotiated() { return need(channels, this).negotiated; }
      get id() { return need(channels, this).stream; }
      get readyState() { return need(channels, this).state; }
      get bufferedAmount() { return need(channels, this).buffered; }
      get bufferedAmountLowThreshold() { return need(channels, this).low; }
      set bufferedAmountLowThreshold(v) { need(channels, this).low = v >>> 0; }
      get binaryType() { return need(channels, this).binary; }
      set binaryType(v) {
        const c = need(channels, this);
        if (v === 'blob' || v === 'arraybuffer') c.binary = v;
      }
      send(data) {
        const c = need(channels, this);
        if (arguments.length === 0) throw new TypeError('nothing to send');
        if (internals.isBlob(data)) data = internals.blobBytes(data);
        else if (data instanceof CallBuffer) data = new CallBytes(data);
        else if (!bufferView(data)) data = `${data}`;
        if (c.state !== 'open') fail('InvalidStateError', 'the channel is not open');
        const size = typeof data === 'string' ? data.length : data.byteLength;
        if (size <= MAX_MESSAGE && c.buffered + size > MAX_BUFFERED) fail('OperationError', 'too much waits to be sent');
        const sent = lent.callSend(c.peer.id, c.number, data);
        if (sent === -1) throw new TypeError(`a message has ${MAX_MESSAGE} bytes at most`);
        if (sent < 0) fail('OperationError', 'the connection is lost');
        c.buffered += sent;
        c.sent++;
        c.sentBytes += sent;
      }
      close() {
        const c = need(channels, this);
        if (c.state === 'closing' || c.state === 'closed') return;
        c.state = 'closing';
        // Its end is told even if the line is gone.
        if (!lent.callSay(c.peer.id, SHUT, [c.number])) native.task(() => shut(c.peer, c.number));
      }
    }
    tag(RTCDataChannel);
    defineHandlers([RTCDataChannel.prototype], ['open', 'message', 'bufferedamountlow', 'error', 'closing', 'close']);
    const channelOf = (peer, number, about) => {
      const object = new RTCDataChannel(only);
      const c = assign(create(null), {
        object, peer, number, state: 'connecting', buffered: 0, low: 0, binary: 'arraybuffer', sent: 0, sentBytes: 0, received: 0, receivedBytes: 0,
      }, about);
      channels.set(object, c);
      peer.channels.set(number, c);
      return c;
    };
    const shut = (p, number, error) => {
      const c = p.channels.get(number);
      if (c === undefined) return;
      p.channels.delete(number);
      if (c.state === 'closed') return;
      if (c.state !== 'connecting') p.ended++;
      if (c.state === 'open') {
        c.state = 'closing';
        fire(c.object, 'closing');
      }
      c.state = 'closed';
      if (error) fire(c.object, 'error');
      fire(c.object, 'close');
    };
    const shutAll = (p, error) => { for (const number of each([...each(p.channels.keys())])) shut(p, number, error); };

    // ----- tracks -----

    // What this browser sends and takes: sound, and pictures in what `lean_shell::call_pictures` makes and takes.
    const KINDS = { __proto__: null, audio: 0, video: 0 };
    const CODECS = { __proto__: null, audio: [{ __proto__: null, mimeType: 'audio/opus', clockRate: 48000, channels: 2, sdpFmtpLine: 'minptime=10;useinbandfec=1' }], video: [
      { __proto__: null, mimeType: 'video/H264', clockRate: 90000, sdpFmtpLine: 'level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f' },
      { __proto__: null, mimeType: 'video/VP8', clockRate: 90000 },
    ] };
    const MAX_LINES = 100;
    const senders = new WeakMap(), receivers = new WeakMap(), transceivers = new WeakMap();
    const media = () => (the('MediaStream'), internals.tracks);
    const DIRECTIONS = { __proto__: null, sendrecv: [true, true], sendonly: [true, false], recvonly: [false, true], inactive: [false, false], stopped: [false, false] };
    const sends = (d) => d !== null && DIRECTIONS[d][0], receives = (d) => d !== null && DIRECTIONS[d][1];
    const directionOf = (out, back) => (out ? back ? 'sendrecv' : 'sendonly' : back ? 'recvonly' : 'inactive');
    const wayFor = (v) => {
      v = `${v}`;
      if (!(v in DIRECTIONS) || v === 'stopped') throw new TypeError(`'${v}' is no direction`);
      return v;
    };
    const kindOf = (v) => {
      if (!(v in KINDS)) fail('NotSupportedError', `there are no calls with '${v}' here`);
      return v;
    };
    const trackFor = (v) => {
      const t = media().of(v);
      if (t === undefined) throw new TypeError('this is no MediaStreamTrack');
      return t;
    };
    // call_pictures can decode VP8, but the only video encoder is H.264.
    const available = (kind, sending) => sending && kind === 'video' ? [CODECS.video[0]] : CODECS[kind];
    internals.rtpSupports = (kind, type, sending) =>
      listSome(available(kind, sending), c => apply(toLowerCase, c.mimeType, []) === type);
    const capabilitiesOf = (kind, sending = false) => {
      const known = available(asText(kind), sending);
      return known === undefined ? null : { codecs: listMap(known, (c) => ({ ...c })), headerExtensions: [] };
    };
    const limitsOf = (given) => {
      const list = [];
      for (const one of each(pageSequence(given))) {
        const { active = true, maxBitrate, scaleResolutionDownBy, maxFramerate, rid } = dictionary(one, 'an encoding');
        const limit = { __proto__: null, active: !!active };
        const number = (name, v, least) => {
          if (v === undefined) return;
          v = +v;
          if (!(v >= least && v < 1e12)) throw new RangeError(`${name} is too small or no number`);
          limit[name] = v;
        };
        number('maxBitrate', maxBitrate, 0);
        number('scaleResolutionDownBy', scaleResolutionDownBy, 1);
        number('maxFramerate', maxFramerate, 0);
        if (rid !== undefined) {
          limit.rid = `${rid}`;
          if (!wordIs(limit.rid)) throw new TypeError('a rid has letters and digits, 16 at most');
        }
        listPush(list, limit);
      }
      return list;
    };
    const wordIs = (text) => {
      if (text.length === 0 || text.length > 16) return false;
      for (let i = 0; i < text.length; i++) {
        const c = apply(unitAt, text, [i]) | 32;
        if (!(c >= 97 && c <= 122 || c >= 48 && c <= 57)) return false;
      }
      return true;
    };

    class RTCRtpSender {
      constructor(key) { guard(key); }
      get track() { return need(senders, this).track?.object ?? null; }
      get transport() { return need(senders, this) && null; }
      get dtmf() { return need(senders, this) && null; }
      replaceTrack(track) {
        return attempt(() => {
          const l = need(senders, this);
          const t = track === null ? null : trackFor(track);
          if (t !== null && t.sound !== (l.kind === 'audio')) throw new TypeError('the track is of the other kind');
          if (l.stopped) fail('InvalidStateError', 'the transceiver is stopped');
          return chain(l.peer, (done) => {
            l.track = t;
            wire(l);
            done();
          });
        });
      }
      getParameters() {
        const l = need(senders, this);
        l.transaction = newUuid();
        return {
          transactionId: l.transaction, encodings: listMap(l.limits, (e) => ({ ...e })), codecs: capabilitiesOf(l.kind, true).codecs, headerExtensions: [],
          rtcp: { cname: '', reducedSize: true }, degradationPreference: 'balanced',
        };
      }
      setParameters(parameters) {
        return attempt(() => {
          const l = need(senders, this);
          const { encodings, transactionId } = dictionary(parameters, 'the parameters');
          const limits = limitsOf(encodings);
          if (l.stopped || l.transaction === null) fail('InvalidStateError', 'getParameters comes first');
          let isSame = limits.length === l.limits.length && `${transactionId}` === l.transaction;
          for (let i = 0; isSame && i < limits.length; i++) isSame = limits[i].rid === l.limits[i].rid;
          if (!isSame) fail('InvalidModificationError', 'the encodings are others');
          l.transaction = null;
          l.limits = limits;
          wire(l);
          return Promise.resolve();
        });
      }
      setStreams(...streams) {
        const l = need(senders, this);
        l.streams = namesOf(streams);
        if (l.peer.chain.length === 0) look(l.peer);
      }
      getStats() { return statsOf(need(senders, this).peer); }
      static getCapabilities(kind) { return capabilitiesOf(kind, true); }
    }
    tag(RTCRtpSender);
    class RTCRtpReceiver {
      constructor(key) { guard(key); }
      get track() { return need(receivers, this).given.object; }
      get transport() { return need(receivers, this) && null; }
      getParameters() { return { codecs: capabilitiesOf(need(receivers, this).kind).codecs, headerExtensions: [], rtcp: { cname: '', reducedSize: true } }; }
      getContributingSources() { return need(receivers, this) && []; }
      getSynchronizationSources() { return need(receivers, this) && []; }
      getStats() { return statsOf(need(receivers, this).peer); }
      static getCapabilities(kind) { return capabilitiesOf(kind); }
    }
    tag(RTCRtpReceiver);
    class RTCRtpTransceiver {
      constructor(key) { guard(key); }
      get mid() { return need(transceivers, this).mid; }
      get sender() { return need(transceivers, this).sender; }
      get receiver() { return need(transceivers, this).receiver; }
      get direction() { return need(transceivers, this).direction; }
      set direction(v) {
        const l = need(transceivers, this);
        v = wayFor(v);
        if (l.stopped) fail('InvalidStateError', 'the transceiver is stopped');
        l.direction = v;
        if (l.peer.chain.length === 0) look(l.peer);
      }
      get currentDirection() { return need(transceivers, this).current; }
      stop() {
        const l = need(transceivers, this);
        if (l.peer.signaling === 'closed') fail('InvalidStateError', 'the connection is closed');
        if (l.stopped) return;
        stopLine(l, true);
        if (l.peer.chain.length === 0) look(l.peer);
      }
      setCodecPreferences(codecs) {
        const l = need(transceivers, this), ordered = [];
        for (const value of each(pageSequence(codecs))) {
          const { mimeType, clockRate, channels, sdpFmtpLine } = dictionary(value, 'a codec');
          if (mimeType === undefined || clockRate === undefined) throw new TypeError('missing codec type or clock rate');
          const type = apply(toLowerCase, asText(mimeType), []), rate = +clockRate;
          const codec = listFind(CODECS[l.kind], c => apply(toLowerCase, c.mimeType, []) === type
            && c.clockRate === rate && c.channels === channels && (c.sdpFmtpLine ?? '') === (sdpFmtpLine ?? ''));
          if (!codec) fail('InvalidModificationError', 'unsupported codec');
          if (listIndexOf(ordered, codec) < 0) listPush(ordered, codec);
        }
        l.codecs = ordered;
      }
    }
    tag(RTCRtpTransceiver);
    const RTCTrackEvent = eventClass('RTCTrackEvent', Event, { receiver: null, track: null, streams: null, transceiver: null });
    const namesOf = (streams) => {
      const names = [];
      for (const stream of each(streams)) {
        const name = media().nameOf(stream);
        if (name === undefined) throw new TypeError('this is no MediaStream');
        listPush(names, name);
      }
      return names;
    };
    // A medium of a connection, with one object for each of its three sides.
    const newLine = (p, kind, direction, track, streams, limits, byTrack) => {
      if (p.lines.length >= MAX_LINES) fail('OperationError', 'there are too many media');
      const number = ++p.lineCount;
      line(p);
      const id = p.id === 0 ? 0 : lent.callReceive(p.id, number, kind === 'audio');
      const given = media().make(id, kind === 'audio', '');
      // Until something comes.
      given.muted = true;
      const l = { __proto__: null,
        peer: p, number, kind, mid: null, direction, current: null, stopped: false, track, streams, limits, byTrack, sent: false, said: null, saidStreams: null,
        given, from: [], fired: false, name: track?.name ?? newUuid(), transaction: null,
        object: new RTCRtpTransceiver(only), sender: new RTCRtpSender(only), receiver: new RTCRtpReceiver(only),
      };
      transceivers.set(l.object, l);
      senders.set(l.sender, l);
      receivers.set(l.receiver, l);
      listPush(p.lines, l);
      return l;
    };
    // Has the host send and take what was agreed on.
    const wire = (l) => {
      if (l.mid === null || l.peer.id === 0) return;
      const out = !l.stopped && sends(l.current) && l.track !== null, numbers = [], names = [];
      l.sent ||= out;
      for (const e of each(l.limits)) {
        listAdd(numbers, e.active ? 1 : 0, Math.min(e.maxBitrate ?? 0, 4e9), Math.min((e.scaleResolutionDownBy ?? 1) * 1000, 1e6), Math.min((e.maxFramerate ?? 0) * 1000, 1e6));
        listPush(names, e.rid ?? '');
      }
      lent.callWire(l.peer.id, l.number, l.mid, out ? l.track.id : 0, !l.stopped && receives(l.current), numbers, names);
    };
    const stopLine = (l, told) => {
      if (l.stopped) return;
      l.stopped = true;
      l.direction = 'stopped';
      wire(l);
      leaveStreams(l);
      if (told) native.task(() => media().finish(l.given, true));
      else media().finish(l.given, false);
    };
    const leaveStreams = (l) => {
      for (const name of each(l.from)) {
        const stream = l.peer.streams.get(name);
        if (stream !== undefined) media().take(stream, l.given);
      }
      l.from = [];
    };
    const byMid = (p, mid) => {
      for (const l of each(p.lines)) if (l.mid === mid) return l;
      return undefined;
    };
    // What the other side says of a medium. Returns the event for the page, if there is one.
    const heed = (l, medium) => {
      const p = l.peer, names = medium.sends ? listFilter(apply(split, medium.streams, [' ']), (s) => s !== '') : [];
      for (const name of each(l.from)) {
        if (listIndexOf(names, name) < 0 && p.streams.has(name)) media().take(p.streams.get(name), l.given);
      }
      const streams = [];
      for (const name of each(names)) {
        let stream = p.streams.get(name);
        if (stream === undefined) p.streams.set(name, stream = media().stream(name, [l.given]));
        else media().put(stream, l.given);
        listPush(streams, stream);
      }
      l.from = names;
      const isNew = medium.sends && !l.fired;
      l.fired = medium.sends;
      if (!medium.sends) media().mute(l.given, true);
      return isNew ? new RTCTrackEvent('track', { receiver: l.receiver, track: l.given.object, streams, transceiver: l.object }) : null;
    };
    const isOpen = (medium) => !medium.off && medium.kind in KINDS;
    // The media of an offer or an answer of the other side.
    const heedAll = (p, isOffer) => {
      const events = [];
      for (const medium of each(p.told)) {
        let l = byMid(p, medium.mid);
        if (!isOpen(medium)) {
          if (l !== undefined && !isOffer) {
            stopLine(l, true);
            l.said = 'stopped';
          }
          continue;
        }
        if (l === undefined && isOffer) {
          for (const one of each(p.lines)) {
            if (one.mid === null && !one.stopped && one.byTrack && one.kind === medium.kind) {
              l = one;
              break;
            }
          }
          l ??= newLine(p, medium.kind, 'recvonly', null, [], [{ __proto__: null, active: true }], false);
          l.mid = medium.mid;
        }
        if (l === undefined || l.stopped) continue;
        const event = heed(l, medium);
        if (event !== null) listPush(events, event);
        if (!isOffer) {
          l.current = directionOf(canSend(l) && sends(l.direction) && medium.receives, receives(l.direction) && medium.sends);
          wire(l);
        }
      }
      for (const event of each(events)) dispatch(p.object, event, true);
    };
    // The lines of an offer, as `lean_call::words` has them.
    const canSend = l => l.kind !== 'video' || !l.codecs?.length || listIndexOf(l.codecs, CODECS.video[0]) >= 0;
    const addLine = (numbers, texts, l, mid, out, back) => {
      out = out && canSend(l);
      const layers = out && l.kind === 'video' && l.limits.length > 1 ? l.limits : [];
      listAdd(numbers, l.kind === 'video' ? 1 : 0, out, back, layers.length);
      if (l.kind === 'video') {
        const codecs = out ? available('video', true) : l.codecs ?? [];
        listPush(numbers, codecs.length);
        for (const c of each(codecs)) listPush(numbers, c === CODECS.video[0] ? 2 : 1);
      }
      listAdd(texts, mid, firstStream(l) ?? '', l.name);
      for (const e of each(layers)) listPush(texts, e.rid);
    };
    const forget = (p) => {
      // Names from an offer that nobody has answered.
      for (const l of each(p.fresh)) l.mid = null;
      p.fresh.clear();
    };

    // ----- connections -----

    const settingsOf = (given) => {
      given = dictionary(given, 'the configuration');
      const servers = [], shownServers = [];
      const { iceServers, iceTransportPolicy = 'all', bundlePolicy = 'balanced', rtcpMuxPolicy = 'require', iceCandidatePoolSize = 0 } = given;
      if (iceTransportPolicy !== 'all' && iceTransportPolicy !== 'relay') throw new TypeError('iceTransportPolicy is all or relay');
      if (iceServers !== undefined) {
        for (const server of each(pageSequence(iceServers))) {
          const { urls: one, url, username, credential } = dictionary(server, 'a server');
          const urls = one ?? url;
          if (urls === undefined) throw new TypeError('a server needs urls');
          const list = [];
          if (typeof urls === 'string') listPush(list, urls);
          else for (const item of each(pageSequence(urls))) listPush(list, `${item}`);
          if (list.length === 0) fail('SyntaxError', 'a server needs urls');
          for (const text of each(list)) {
            const scheme = apply(toLowerCase, apply(cut, text, [0, apply(indexOf, text, [':'])]), []);
            if (scheme !== 'stun' && scheme !== 'stuns' && scheme !== 'turn' && scheme !== 'turns') fail('SyntaxError', `'${text}' is no server`);
            const passesOn = begins(scheme, 'turn');
            if (passesOn && (username === undefined || credential === undefined)) fail('InvalidAccessError', 'a TURN server needs username and credential');
            if (servers.length < MAX_SERVERS) listPush(servers, [text, passesOn ? `${username}` : '', passesOn ? `${credential}` : '']);
          }
          const entry = { __proto__: null, urls: list };
          if (username !== undefined) entry.username = `${username}`;
          if (credential !== undefined) entry.credential = `${credential}`;
          listPush(shownServers, entry);
        }
      }
      return {
        servers, relayed: iceTransportPolicy === 'relay',
        given: { iceServers: shownServers, iceTransportPolicy, bundlePolicy: `${bundlePolicy}`, rtcpMuxPolicy: `${rtcpMuxPolicy}`, iceCandidatePoolSize: iceCandidatePoolSize & 255 },
      };
    };
    // Opens the line when it is needed for the first time.
    const line = (p) => {
      if (p.id === 0 && !p.lost) {
        p.id = lent.callOpen(p.settings.relayed);
        if (p.id === 0) p.lost = true;
        else {
          open.set(p.id, p);
          nameServers(p);
        }
      }
      return p.id;
    };
    const nameServers = (p) => {
      const texts = [];
      for (const { 0: url, 1: user, 2: password } of each(p.settings.servers)) listAdd(texts, url, user, password);
      lent.callSay(p.id, 3, [p.settings.servers.length], texts);
    };
    // Asks a question. The answers come in the order of the questions, and there is only one at a time.
    const ask = (p, what, numbers, texts, done, failed) => {
      p.asked = { done, failed };
      if (line(p) !== 0 && lent.callSay(p.id, what, numbers, texts)) return;
      p.asked = null;
      failed(broken('the connection cannot be made'));
    };
    // One thing after the other, as the standard has it. `work` calls one of its arguments once.
    const chain = (p, work) => {
      const { promise, resolve, reject } = Promise.withResolvers();
      if (p.signaling === 'closed') {
        reject(new DOMException('the connection is closed', 'InvalidStateError'));
        return promise;
      }
      const next = () => {
        // What comes after the end is never answered.
        if (p.signaling === 'closed') return;
        listShift(p.chain);
        if (p.chain.length > 0) begin(p);
        else look(p);
      };
      listPush(p.chain, () => {
        const done = (value) => { if (p.signaling !== 'closed') resolve(value); next(); };
        const failed = (error) => { if (p.signaling !== 'closed') reject(error); next(); };
        try {
          work(done, failed);
        } catch (e) {
          failed(e);
        }
      });
      if (p.chain.length === 1) begin(p);
      return promise;
    };
    const begin = (p) => { p.chain[0](); };
    const wrongState = (p) => fail('InvalidStateError', `not in the state '${p.signaling}'`);
    const firstStream = (l) => l.streams.length ? l.streams[0] : undefined;
    // Whether the other side has to hear something new.
    const isNeeded = (p) => {
      if (p.restarts || p.wantsData && !p.hasData) return true;
      for (const l of each(p.lines)) {
        if (l.stopped ? l.said !== null && l.said !== 'stopped' : l.said !== l.direction || l.saidStreams !== firstStream(l)) return true;
      }
      return false;
    };
    const look = (p) => {
      if (p.looking || !isNeeded(p) || p.signaling !== 'stable') return;
      p.looking = true;
      native.task(() => {
        p.looking = false;
        if (p.signaling === 'stable' && p.chain.length === 0 && isNeeded(p)) fire(p.object, 'negotiationneeded');
      });
    };
    const makeOffer = (p, restart, done, failed) => {
      const lines = listFilter(p.lines, (l) => l.mid !== null || !l.stopped), numbers = [restart || p.restarts, p.wantsData || p.hasData, lines.length], texts = [];
      for (const l of each(lines)) addLine(numbers, texts, l, p.fresh.has(l) ? '' : l.mid ?? '', sends(l.direction), receives(l.direction));
      ask(p, OFFER, numbers, texts, (made) => {
        p.offer = { type: 'offer', sdp: made[0], lines: listMap(lines, (l, i) => ({ l, mid: made[i + 1], direction: l.direction, stream: firstStream(l) })) };
        done({ type: 'offer', sdp: made[0] });
      }, failed);
    };
    const makeAnswer = (p, done, failed) => {
      // What is not taken is refused.
      const numbers = [0], texts = [];
      for (const medium of each(p.told)) {
        if (medium.off || medium.kind !== 'audio' && medium.kind !== 'video') continue;
        numbers[0]++;
        const l = byMid(p, medium.mid);
        if (l !== undefined && !l.stopped) {
          addLine(numbers, texts, l, medium.mid, sends(l.direction) && medium.receives, receives(l.direction) && medium.sends);
          continue;
        }
        listAdd(numbers, medium.kind === 'video' ? 1 : 0, 0, 0, 0);
        if (medium.kind === 'video') listPush(numbers, 0);
        listAdd(texts, medium.mid, '', '');
      }
      ask(p, ANSWER, numbers, texts, (made) => {
        p.answer = { type: 'answer', sdp: made[0] };
        done({ type: 'answer', sdp: made[0] });
      }, failed);
    };
    const turn = (p, state) => {
      if (p.signaling === state) return;
      p.signaling = state;
      fire(p.object, 'signalingstatechange');
    };
    const agree = (p, local, remote) => {
      p.local = local;
      p.remote = remote;
      p.pendingLocal = p.pendingRemote = p.offer = p.answer = null;
      p.fresh.clear();
      p.hasData ||= lineOf(remote.sdp, 'm=application') !== null;
      p.restarts = false;
      turn(p, 'stable');
    };
    const gather = (p, sdp) => {
      const fragment = lineOf(sdp, 'a=ice-ufrag:');
      if (p.fragment === fragment) return;
      p.fragment = fragment;
      p.ways = [];
      const bundle = lineOf(sdp, 'a=group:BUNDLE ');
      p.mid = bundle ? apply(split, bundle, [' ', 1])[0] : lineOf(sdp, 'a=mid:');
      p.midIndex = 0;
      if (bundle) {
        let index = -1;
        for (const line of each(apply(split, sdp, ['\n', 65536]))) {
          if (begins(line, 'm=')) index++;
          if (apply(trimText, line, []) === `a=mid:${p.mid}`) { p.midIndex = index; break; }
        }
      }
      native.task(() => {
        if (p.signaling === 'closed') return;
        p.gathering = 'gathering';
        fire(p.object, 'icegatheringstatechange');
        // The ways follow as tasks of their own.
        lent.callSay(p.id, GATHER);
      });
    };
    const setLocal = (p, type, sdp, done, failed) => {
      const isOffer = type === 'offer';
      if (type === 'rollback') {
        if (p.signaling !== 'have-local-offer') wrongState(p);
        forget(p);
        p.pendingLocal = p.offer = null;
        turn(p, 'stable');
        return done();
      }
      if (type === 'pranswer') fail('NotSupportedError', 'there are no preliminary answers');
      if (isOffer ? p.signaling !== 'stable' && p.signaling !== 'have-local-offer' : p.signaling !== 'have-remote-offer') wrongState(p);
      const set = () => {
        // A text that script has changed is what it sees, but nothing else follows from that.
        const d = { __proto__: null, type, sdp: sdp === '' ? (isOffer ? p.offer : p.answer).sdp : sdp };
        if (isOffer) {
          p.pendingLocal = d;
          for (const { l, mid, direction, stream } of each(p.offer.lines)) {
            if (l.mid === null || p.fresh.has(l)) {
              l.mid = mid;
              p.fresh.add(l);
            }
            l.said = direction;
            l.saidStreams = stream;
          }
          turn(p, 'have-local-offer');
        } else {
          for (const medium of each(p.told)) {
            const l = isOpen(medium) ? byMid(p, medium.mid) : undefined;
            if (l === undefined || l.stopped) continue;
            if (rejected(d.sdp, medium.mid)) {
              stopLine(l, true);
              l.said = 'stopped';
              continue;
            }
            l.said = l.direction;
            l.saidStreams = firstStream(l);
            l.current = directionOf(canSend(l) && sends(l.direction) && medium.receives, receives(l.direction) && medium.sends);
            wire(l);
          }
          agree(p, d, p.pendingRemote);
        }
        if (p.signaling !== 'closed') gather(p, d.sdp);
        done();
      };
      if ((isOffer ? p.offer : p.answer) !== null) set();
      else if (sdp !== '') fail('InvalidModificationError', 'this description was not made here');
      else if (isOffer) makeOffer(p, false, set, failed);
      else makeAnswer(p, set, failed);
    };
    const rejected = (sdp, mid) => {
      let zero = false;
      for (const line of each(apply(split, sdp, ['\n', 65536]))) {
        const text = apply(trimText, line, []);
        if (begins(text, 'm=')) zero = begins(text, 'm=video 0 ');
        else if (text === `a=mid:${mid}`) return zero;
      }
      return false;
    };
    // Whether a description takes several qualities of a medium.
    const takesLayers = (sdp, mid) => {
      let isIt = false, takes = false;
      for (const line of each(apply(split, sdp, ['\n', 65536]))) {
        const text = apply(trimText, line, []);
        if (begins(text, 'm=')) {
          if (isIt) return takes;
          takes = false;
        } else if (text === `a=mid:${mid}`) isIt = true;
        else if (begins(text, 'a=simulcast:') && apply(includes, text, ['recv'])) takes = true;
      }
      return isIt && takes;
    };
    const setRemote = (p, type, sdp, done, failed) => {
      const isOffer = type === 'offer';
      if (type === 'rollback' || type === 'pranswer') fail('NotSupportedError', `there is no ${type} of the other side`);
      if (isOffer ? p.signaling === 'closed' : p.signaling !== 'have-local-offer') wrongState(p);
      ask(p, REMOTE, [isOffer], [sdp], (texts, numbers) => {
        p.told = [];
        for (let i = 0; i < numbers[0]; i++) {
          listPush(p.told, {
            sends: numbers[3 * i + 1] === 1, receives: numbers[3 * i + 2] === 1, off: numbers[3 * i + 3] === 1,
            mid: texts[4 * i], kind: texts[4 * i + 1], streams: texts[4 * i + 2],
          });
        }
        const d = { __proto__: null, type, sdp };
        if (isOffer) {
          // An offer of this side gives way.
          forget(p);
          p.pendingLocal = p.offer = p.answer = null;
          p.pendingRemote = d;
          turn(p, 'have-remote-offer');
        } else {
          for (const l of each(p.lines)) if (l.limits.length > 1 && l.mid !== null && !takesLayers(sdp, l.mid)) {
            // Only one quality is taken: the best.
            let best = l.limits[0];
            for (const e of each(l.limits)) if ((e.scaleResolutionDownBy ?? 1) < (best.scaleResolutionDownBy ?? 1)) best = e;
            const { rid, ...one } = best;
            l.limits = [setPrototypeOf(one, null)];
          }
          agree(p, p.pendingLocal, d);
        }
        if (p.signaling !== 'closed') heedAll(p, isOffer);
        done();
      }, failed);
    };
    // Older ones pass functions and get no promise that says something.
    const orCalls = (promise, done, failed) => {
      if (typeof done !== 'function') return promise;
      done = forLater(done);
      failed = typeof failed === 'function' ? forLater(failed) : undefined;
      whenSettled(promise, (value) => { done(value); }, (error) => { failed?.(error); });
      return Promise.resolve();
    };
    const attempt = (f) => {
      try {
        return f();
      } catch (e) {
        return Promise.reject(e);
      }
    };
    class RTCPeerConnection extends EventTarget {
      constructor(configuration) {
        super();
        peers.set(this, { __proto__: null,
          object: this, id: 0, lost: false, settings: settingsOf(configuration), signaling: 'stable', ice: 'new', state: 'new', gathering: 'new',
          local: null, remote: null, pendingLocal: null, pendingRemote: null, offer: null, answer: null, told: [], ways: [], fragment: null, mid: null,
          chain: [], asked: null, looking: false, restarts: false, wantsData: false, hasData: false, channels: new Map(), number: 0, opened: 0, ended: 0,
          counts: [], lines: [], lineCount: 0, streams: new Map(), fresh: new Set(),
        });
      }
      get signalingState() { return need(peers, this).signaling; }
      get iceGatheringState() { return need(peers, this).gathering; }
      get iceConnectionState() { return need(peers, this).ice; }
      get connectionState() { return need(peers, this).state; }
      get canTrickleIceCandidates() { return need(peers, this).remote === null && need(peers, this).pendingRemote === null ? null : true; }
      get localDescription() { const p = need(peers, this); return shown(p, p.pendingLocal ?? p.local); }
      get currentLocalDescription() { const p = need(peers, this); return shown(p, p.local); }
      get pendingLocalDescription() { const p = need(peers, this); return shown(p, p.pendingLocal); }
      get remoteDescription() { const p = need(peers, this); return taken(p.pendingRemote ?? p.remote); }
      get currentRemoteDescription() { return taken(need(peers, this).remote); }
      get pendingRemoteDescription() { return taken(need(peers, this).pendingRemote); }
      createOffer(options, failed, more) {
        return attempt(() => {
          const p = need(peers, this);
          const isOld = typeof options === 'function';
          const { iceRestart, offerToReceiveAudio, offerToReceiveVideo } = dictionary(isOld ? more : options, 'the options'), restart = !!iceRestart;
          const promise = chain(p, (done, no) => {
            if (p.signaling !== 'stable' && p.signaling !== 'have-local-offer') wrongState(p);
            // As older pages ask for it.
            const ask = (kind) => {
              if (listFilter(p.lines, (l) => l.kind === kind && !l.stopped).length === 0) newLine(p, kind, 'recvonly', null, [], [{ __proto__: null, active: true }], false);
            };
            if (offerToReceiveAudio) ask('audio');
            if (offerToReceiveVideo) ask('video');
            makeOffer(p, restart, done, no);
          });
          return isOld ? orCalls(promise, options, failed) : promise;
        });
      }
      createAnswer(options, failed) {
        return attempt(() => {
          const p = need(peers, this);
          return orCalls(chain(p, (done, no) => {
            if (p.signaling !== 'have-remote-offer') wrongState(p);
            makeAnswer(p, done, no);
          }), options, failed);
        });
      }
      setLocalDescription(description, done, failed) {
        return attempt(() => {
          const p = need(peers, this);
          const { type, sdp = '' } = dictionary(description, 'the description');
          const known = type === undefined ? undefined : typeOf(type), text = `${sdp}`;
          return orCalls(chain(p, (yes, no) => setLocal(p, known ?? (p.signaling === 'have-remote-offer' ? 'answer' : 'offer'), text, yes, no)), done, failed);
        });
      }
      setRemoteDescription(description, done, failed) {
        return attempt(() => {
          const p = need(peers, this);
          const { type, sdp = '' } = dictionary(description, 'the description');
          const known = typeOf(type), text = `${sdp}`;
          return orCalls(chain(p, (yes, no) => setRemote(p, known, text, yes, no)), done, failed);
        });
      }
      addIceCandidate(candidate, done, failed) {
        return attempt(() => {
          const p = need(peers, this);
          const { candidate: text = '', sdpMid, sdpMLineIndex } = dictionary(candidate, 'the candidate');
          const way = `${text}`;
          if (way !== '' && (sdpMid ?? sdpMLineIndex ?? null) === null) throw new TypeError('a candidate needs sdpMid or sdpMLineIndex');
          return orCalls(chain(p, (yes, no) => {
            if (p.remote === null && p.pendingRemote === null) fail('InvalidStateError', 'there is no description of the other side');
            if (way === '' || lent.callSay(p.id, CANDIDATE, [], [way])) yes();
            else no(broken('this is no candidate'));
          }), done, failed);
        });
      }
      restartIce() {
        const p = need(peers, this);
        if (p.signaling === 'closed' || p.fragment === null) return;
        p.restarts = true;
        if (p.chain.length === 0) look(p);
      }
      getConfiguration() {
        const { given } = need(peers, this).settings;
        return { ...given, iceServers: listMap(given.iceServers, (s) => ({ ...s, urls: copyOf(s.urls) })) };
      }
      setConfiguration(configuration) {
        const p = need(peers, this);
        if (p.signaling === 'closed') wrongState(p);
        const settings = settingsOf(configuration);
        if (p.id !== 0 && settings.relayed !== p.settings.relayed) fail('InvalidModificationError', 'the policy cannot change any more');
        p.settings = settings;
        if (p.id !== 0) nameServers(p);
      }
      createDataChannel(label, options) {
        const p = need(peers, this);
        if (arguments.length === 0) throw new TypeError('a channel needs a label');
        label = `${label}`;
        const { ordered = true, maxPacketLifeTime, maxRetransmits, protocol = '', negotiated = false, id } = dictionary(options, 'the options');
        const about = { __proto__: null,
          label, protocol: `${protocol}`, ordered: !!ordered, negotiated: !!negotiated,
          lifetime: maxPacketLifeTime === undefined ? null : short(maxPacketLifeTime, 'maxPacketLifeTime'),
          again: maxRetransmits === undefined ? null : short(maxRetransmits, 'maxRetransmits'),
          stream: negotiated && id !== undefined ? short(id, 'id') : null,
        };
        if (p.signaling === 'closed') wrongState(p);
        if (bytesIn(label) > 65535 || bytesIn(about.protocol) > 65535) throw new TypeError('the label is too long');
        if (about.lifetime !== null && about.again !== null) throw new TypeError('either maxPacketLifeTime or maxRetransmits');
        if (about.negotiated && about.stream === null) throw new TypeError('a negotiated channel needs an id');
        if (about.stream === 65535) throw new TypeError('there is no such id');
        for (const c of each(p.channels.values())) if (about.stream !== null && c.stream === about.stream) fail('OperationError', 'there is a channel with this id');
        if (line(p) === 0) fail('OperationError', 'the connection cannot be made');
        const more = (n) => (n === null ? 0 : n + 1);
        const number = p.number += 2;
        const c = channelOf(p, number, about);
        if (!lent.callSay(p.id, CHANNEL, [number, about.ordered, more(about.again), more(about.lifetime), more(about.stream)], [label, about.protocol])) {
          p.channels.delete(number);
          fail('OperationError', 'the connection is lost');
        }
        p.wantsData = true;
        if (p.chain.length === 0) look(p);
        return c.object;
      }
      getStats() { return attempt(() => statsOf(need(peers, this))); }
      addTrack(track, ...streams) {
        const p = need(peers, this), t = trackFor(track), names = namesOf(streams), kind = kindOf(t.sound ? 'audio' : 'video');
        if (p.signaling === 'closed') wrongState(p);
        let l;
        for (const one of each(p.lines)) {
          if (one.track === t && !one.stopped) fail('InvalidAccessError', 'the track is there already');
          if (l === undefined && one.track === null && one.kind === kind && !one.stopped && !one.sent) l = one;
        }
        if (l === undefined) l = newLine(p, kind, 'sendrecv', t, names, [{ __proto__: null, active: true }], true);
        else {
          l.track = t;
          l.name = t.name;
          l.streams = names;
          l.direction = directionOf(true, receives(l.direction));
          wire(l);
        }
        if (p.chain.length === 0) look(p);
        return l.sender;
      }
      removeTrack(sender) {
        const p = need(peers, this), l = senders.get(sender);
        if (l === undefined) throw new TypeError('this is no RTCRtpSender');
        if (p.signaling === 'closed') wrongState(p);
        if (l.peer !== p) fail('InvalidAccessError', 'the sender is of another connection');
        if (l.track === null || l.stopped) return;
        l.track = null;
        l.direction = directionOf(false, receives(l.direction));
        wire(l);
        if (p.chain.length === 0) look(p);
      }
      addTransceiver(what, init) {
        const p = need(peers, this);
        const t = typeof what === 'string' ? null : trackFor(what), kind = kindOf(t === null ? what : t.sound ? 'audio' : 'video');
        const { direction = 'sendrecv', streams, sendEncodings } = dictionary(init, 'the settings');
        const names = streams === undefined ? [] : namesOf(pageSequence(streams)), way = wayFor(direction);
        let limits = sendEncodings === undefined ? [] : limitsOf(sendEncodings);
        if (limits.length === 0 || kind === 'audio') limits = [limits.length ? limits[0] : { __proto__: null, active: true }];
        if (limits.length > 1) for (const e of each(limits)) if (e.rid === undefined) throw new TypeError('each encoding needs a rid');
        // The best are the last ones.
        if (limits.length > 3) limits.length = 3;
        if (p.signaling === 'closed') wrongState(p);
        const l = newLine(p, kind, way, t, names, limits, false);
        if (p.chain.length === 0) look(p);
        return l.object;
      }
      getSenders() { return listMap(listFilter(need(peers, this).lines, (l) => !l.stopped), (l) => l.sender); }
      getReceivers() { return listMap(listFilter(need(peers, this).lines, (l) => !l.stopped), (l) => l.receiver); }
      getTransceivers() { return listMap(listFilter(need(peers, this).lines, (l) => !l.stopped), (l) => l.object); }
      close() {
        const p = need(peers, this);
        if (p.signaling === 'closed') return;
        p.signaling = p.ice = p.state = 'closed';
        for (const l of each(p.lines)) stopLine(l, false);
        end(p);
        // No event but those of the channels.
        native.task(() => shutAll(p));
      }
    }
    tag(RTCPeerConnection);
    defineHandlers([RTCPeerConnection.prototype], ['negotiationneeded', 'icecandidate', 'icecandidateerror', 'signalingstatechange', 'iceconnectionstatechange',
      'icegatheringstatechange', 'connectionstatechange', 'datachannel', 'track']);
    const statsOf = (p) => {
      const { promise, resolve } = Promise.withResolvers();
      if (p.counts.length < 100 && p.id !== 0 && lent.callSay(p.id, STATS)) listPush(p.counts, resolve);
      else resolve(reportOf(p, create(null)));
      return promise;
    };
    // Gives the line back. Whoever waits for numbers gets the last ones.
    const end = (p) => {
      if (p.id !== 0) {
        lent.callSay(p.id, CLOSE);
        lent.callEnd(p.id);
        open.delete(p.id);
      }
      for (const resolve of each(p.counts)) resolve(reportOf(p, create(null)));
      p.counts = [];
    };
    const become = (p, ice, state) => {
      const isIce = p.ice !== ice, isState = p.state !== state;
      p.ice = ice;
      p.state = state;
      if (isIce) fire(p.object, 'iceconnectionstatechange');
      if (isState && p.state === state) fire(p.object, 'connectionstatechange');
    };
    const STATES = [['checking', 'connecting'], ['connected', 'connected'], ['disconnected', 'disconnected'], ['failed', 'failed'], ['disconnected', 'disconnected']];
    const wayOf = (p, candidate) => new RTCIceCandidate({ candidate, sdpMid: p.mid, sdpMLineIndex: p.midIndex ?? 0, usernameFragment: p.fragment });
    const answered = (p, isGood, a, b) => {
      const { asked } = p;
      p.asked = null;
      if (isGood) asked?.done(a, b);
      else asked?.failed(a);
    };
    internals.callNews = (id, what, numbers, texts, data) => {
      const p = open.get(id);
      if (p === undefined) return;
      switch (what) {
        case 1: case 2: return answered(p, true, texts, numbers);
        case 3: return answered(p, false, broken(texts[0]));
        case 4:
          if (p.gathering !== 'gathering') return;
          listPush(p.ways, texts[0]);
          dispatch(p.object, new RTCPeerConnectionIceEvent('icecandidate', { candidate: wayOf(p, texts[0]) }), true);
          return;
        case 5:
          if (p.gathering !== 'gathering') return;
          p.gathering = 'complete';
          fire(p.object, 'icegatheringstatechange');
          if (p.signaling !== 'closed') dispatch(p.object, new RTCPeerConnectionIceEvent('icecandidate', { candidate: null }), true);
          return;
        case 6: {
          // The other side has said goodbye.
          if (numbers[0] === 4) shutAll(p);
          const { 0: ice, 1: state } = STATES[numbers[0]];
          if (p.signaling !== 'closed') become(p, ice, state);
          return;
        }
        case 7: {
          const { 0: number } = numbers, stream = numbers[4] === 0 ? null : numbers[4] - 1;
          let c = p.channels.get(number);
          if (c === undefined) {
            // Even ones are ours, and this one has been closed.
            if (number % 2 === 0) return;
            const less = (n) => (n === 0 ? null : n - 1);
            c = channelOf(p, number, {
              label: texts[0], protocol: texts[1], ordered: numbers[1] === 1, again: less(numbers[2]), lifetime: less(numbers[3]), negotiated: false, stream,
            });
            p.opened++;
            c.state = 'open';
            dispatch(p.object, new RTCDataChannelEvent('datachannel', { channel: c.object }), true);
            if (c.state === 'open') fire(c.object, 'open');
            return;
          }
          if (c.state !== 'connecting') return;
          p.opened++;
          c.stream = stream ?? c.stream;
          c.state = 'open';
          fire(c.object, 'open');
          return;
        }
        case 8: {
          const c = p.channels.get(numbers[0]);
          if (c === undefined || c.state !== 'open') return;
          c.received++;
          c.receivedBytes += data.length;
          if (typeof data !== 'string') data = c.binary === 'blob' ? new (the('Blob'))(only, { bytes: data, type: '' }) : data.buffer;
          dispatch(c.object, new (the('MessageEvent'))('message', { data, origin: ownOrigin }), true);
          return;
        }
        case 9: {
          const c = p.channels.get(numbers[0]);
          if (c === undefined) return;
          const before = c.buffered;
          c.buffered = Math.max(0, before - numbers[1]);
          if (before > c.low && c.buffered <= c.low) fire(c.object, 'bufferedamountlow');
          return;
        }
        case 10: return shut(p, numbers[0]);
        case 14: {
          const resolve = listShift(p.counts);
          resolve?.(reportOf(p, setPrototypeOf(JSON.parse(texts[0]), null)));
          return;
        }
        case 16: {
          p.lost = true;
          end(p);
          p.id = 0;
          answered(p, false, broken('the connection is lost'));
          shutAll(p, true);
          if (p.signaling !== 'closed') become(p, 'failed', 'failed');
        }
      }
    };
    return {
      RTCPeerConnection, webkitRTCPeerConnection: RTCPeerConnection, RTCDataChannel, RTCSessionDescription, RTCIceCandidate, RTCPeerConnectionIceEvent,
      RTCDataChannelEvent, RTCStatsReport, RTCRtpSender, RTCRtpReceiver, RTCRtpTransceiver, RTCTrackEvent,
    };
  });
