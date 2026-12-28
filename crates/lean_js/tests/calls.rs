//! `RTCPeerConnection` against a host that plays the process with the network.

#[macro_use]
mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{check, run};
use lean_js::{
    AudioTap, CallEar, CallHost, CallLine, CallWire, CallWord, JsConfig, JsError, JsHost, JsRuntime, LogLevel, MediaId, PermissionAsk, TrackDevice, TrackEar,
    TrackHost, TrackNews, TrackWish,
};

/// All that was said, and who hears the answers.
#[derive(Default)]
struct Net {
    said: Mutex<Vec<CallWord>>,
    ears: Mutex<Vec<Arc<CallEar>>>,
    wires: Mutex<Vec<CallWire>>,
    /// The tracks of the other side.
    tracks: Mutex<Vec<(u32, TrackEar)>>,
}

struct Line {
    net: Arc<Net>,
    ear: Arc<CallEar>,
}

const OFFER: &str = "v=0\r\no=- 1 1 IN IP4 0.0.0.0\r\ns=-\r\nt=0 0\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\na=mid:0\r\na=ice-ufrag:abcd\r\n";

fn word(what: u8, numbers: &[u64], texts: &[&str]) -> CallWord {
    CallWord { what, numbers: numbers.to_vec(), texts: texts.iter().map(|t| t.to_string()).collect(), bytes: Vec::new() }
}

impl CallLine for Line {
    fn receive(&self, _: u32, _: bool, track: u32, ear: TrackEar) -> bool {
        self.net.tracks.lock().unwrap().push((track, ear));
        true
    }
    fn wire(&self, wire: CallWire) {
        self.net.wires.lock().unwrap().push(wire);
    }
    fn send(&self, said: CallWord) -> bool {
        let what = said.what;
        self.net.said.lock().unwrap().push(said.clone());
        match what {
            // The names of the media, of which only the new ones are made up.
            4 if said.numbers[2] > 0 => {
                let mids = (0..said.numbers[2]).map(|i| if said.texts[i as usize * 3].is_empty() { format!("m{i}") } else { said.texts[i as usize * 3].clone() });
                (self.ear)(CallWord { texts: std::iter::once(OFFER.to_owned()).chain(mids).collect(), ..word(1, &[], &[]) });
            }
            // One that sends sound, and one that does not.
            5 if said.texts[0].contains("m=audio") => (self.ear)(word(2, &[1, 1, 1, 0], &["m0", "audio", "their-stream", "t"])),
            5 if said.texts[0].contains("m=video") => (self.ear)(word(2, &[1, 0, 1, 0], &["m0", "video", "", ""])),
            5 if said.texts[0].contains("quiet") => (self.ear)(word(2, &[1, 0, 1, 0], &["m0", "audio", "", ""])),
            // An offer, or an answer.
            4 | 6 => (self.ear)(word(1, &[0], &[OFFER])),
            5 => (self.ear)(word(2, &[1, 1, 1, 0], &["0", "application", "", ""])),
            7 => {
                (self.ear)(word(4, &[], &["candidate:1 1 udp 99 x.local 5000 typ host"]));
                (self.ear)(word(5, &[], &[]));
            }
            15 => (self.ear)(word(14, &[], &["{\"bytesSent\":7}"])),
            _ => {}
        }
        true
    }
}

struct Way(Arc<Net>);

impl CallHost for Way {
    fn open(&self, _: bool, ear: CallEar) -> Option<Box<dyn CallLine>> {
        let ear = Arc::new(ear);
        self.0.ears.lock().unwrap().push(ear.clone());
        Some(Box::new(Line { net: self.0.clone(), ear }))
    }
}

/// One microphone.
struct Mic;

impl TrackHost for Mic {
    fn devices(&self, done: Box<dyn FnOnce(Vec<TrackDevice>) + Send>) {
        done(Vec::new());
    }
    fn open(&self, _: u32, wish: TrackWish, ear: TrackEar) -> bool {
        ear(TrackNews::Open(TrackDevice { sound: wish.sound, ..TrackDevice::default() }));
        true
    }
    fn copy(&self, _: u32, _: u32, _: TrackEar) -> bool {
        false
    }
    fn enable(&self, _: u32, _: bool) {}
    fn shape(&self, _: u32, _: (u32, u32, f64)) {}
    fn stop(&self, _: u32) {}
    fn play(&self, _: MediaId, _: Vec<u32>) {}
    fn tap(&self, _: u32) -> Option<Arc<dyn AudioTap>> {
        None
    }
}

struct Host(Arc<Net>);

impl JsHost for Host {
    no_trusted_types!();
    fn log(&mut self, _: LogLevel, _: &str) {}
    fn uncaught(&mut self, error: &JsError) {
        panic!("{error}");
    }
    fn now(&mut self) -> f64 {
        0.0
    }
    fn track_host(&mut self) -> Option<Arc<dyn TrackHost>> {
        Some(Arc::new(Mic))
    }
    fn ask_permission(&mut self, _: u32, _: PermissionAsk) -> bool {
        true
    }
    fn call_host(&mut self) -> Option<Arc<dyn CallHost>> {
        Some(Arc::new(Way(self.0.clone())))
    }
}

fn open() -> (JsRuntime, Arc<Net>) {
    let net = Arc::<Net>::default();
    let doc = lean_dom::parse_html(b"<p>", None);
    let mut js = JsRuntime::new(JsConfig::default(), Box::new(Host(net.clone())), doc, "https://example.com/").unwrap();
    run(&mut js, "var got = [], note = (v) => { got[got.length] = v }, sorry = (e) => { note(e.name) }, take = () => { const all = got.join(); got = []; return all };");
    (js, net)
}

fn rest(js: &mut JsRuntime) {
    for _ in 0..5 {
        js.run_until_idle(Duration::from_millis(100));
    }
}

/// A connection with one open channel `d`.
fn connected() -> (JsRuntime, Arc<Net>, Arc<CallEar>) {
    let (mut js, net) = open();
    run(&mut js, "var p = new RTCPeerConnection({ iceServers: [{ urls: ['stun:a.example', 'turn:b.example'], username: 'u', credential: 'c' }] });
        for (const t of ['negotiationneeded', 'signalingstatechange', 'icegatheringstatechange', 'connectionstatechange']) p.addEventListener(t, (e) => note(e.type));
        p.onicecandidate = (e) => note(e.candidate && e.candidate.address);
        var d = p.createDataChannel('chat', { protocol: 'x', maxRetransmits: 2 }); d.onopen = () => note('open'); d.onclose = () => note('close');");
    rest(&mut js);
    assert_eq!(run(&mut js, "take()"), "negotiationneeded");
    run(&mut js, "p.setLocalDescription().then(() => note(p.localDescription.type), sorry)");
    rest(&mut js);
    assert_eq!(run(&mut js, "take()"), "signalingstatechange,offer,icegatheringstatechange,x.local,icegatheringstatechange,");
    run(&mut js, "p.setRemoteDescription({ type: 'answer', sdp: p.localDescription.sdp }).then(() => note(p.signalingState), sorry)");
    rest(&mut js);
    assert_eq!(run(&mut js, "take()"), "signalingstatechange,stable");
    let ear = net.ears.lock().unwrap()[0].clone();
    ear(word(6, &[1], &[]));
    ear(word(7, &[2, 1, 3, 0, 2], &["chat", "x"]));
    rest(&mut js);
    assert_eq!(run(&mut js, "take()"), "connectionstatechange,open");
    (js, net, ear)
}

#[test]
fn a_page_connects_and_sends() {
    let (mut js, net, ear) = connected();
    {
        let mut said = net.said.lock().unwrap();
        // The servers by name, the channel, the offer.
        assert_eq!(said[0], word(3, &[2], &["stun:a.example", "", "", "turn:b.example", "u", "c"]));
        assert_eq!(said[1], word(9, &[2, 1, 3, 0, 0], &["chat", "x"]));
        assert_eq!(said[2], word(4, &[0, 1, 0], &[]));
        said.clear();
    }
    check(&mut js, &[
        ("[p.connectionState, p.iceConnectionState, p.iceGatheringState, d.readyState, d.id, d.maxRetransmits, d.maxPacketLifeTime].join()", "connected,connected,complete,open,1,2,"),
        ("p.localDescription.sdp.includes('a=candidate:1 1 udp 99 x.local') && p.localDescription === p.localDescription", "true"),
        ("d.send('h\u{e9}'); d.send(new Uint8Array(70000)); d.bufferedAmount", "70003"),
        ("try { d.send(new Uint8Array(300000)) } catch (e) { e.name }", "TypeError"),
    ]);
    let parts: Vec<_> = net.said.lock().unwrap().drain(..).map(|w| (w.numbers, w.bytes.len())).collect();
    assert_eq!(parts, [(vec![2, 0, 1], 3), (vec![2, 1, 0], 65536), (vec![2, 1, 1], 70000 - 65536)]);

    run(&mut js, "d.bufferedAmountLowThreshold = 10; d.onbufferedamountlow = () => note('low'); d.onmessage = (e) => note(typeof e.data === 'string' ? e.data : e.data.byteLength)");
    ear(word(9, &[2, 3], &[]));
    ear(word(9, &[2, 70000], &[]));
    for (last, bytes) in [(0, b"ab"), (1, b"cd")] {
        ear(CallWord { bytes: bytes.to_vec(), ..word(8, &[2, 0, last], &[]) });
    }
    ear(CallWord { bytes: vec![1; 5], ..word(8, &[2, 1, 1], &[]) });
    rest(&mut js);
    assert_eq!(run(&mut js, "take()"), "low,abcd,5");

    // One of the other side.
    run(&mut js, "p.ondatachannel = (e) => { note(e.channel.label); e.channel.onopen = () => note('there') }");
    ear(word(7, &[1, 1, 0, 0, 4], &["theirs", ""]));
    rest(&mut js);
    assert_eq!(run(&mut js, "take()"), "theirs,there");
    run(&mut js, "p.getStats().then((s) => note([...s.values()].map((v) => v.type).join('+') + s.get('T').bytesSent))");
    rest(&mut js);
    assert_eq!(run(&mut js, "take()"), "peer-connection+transport+candidate-pair+data-channel+data-channel7");

    run(&mut js, "p.close(); p.close(); p.createOffer().catch(sorry); note(p.signalingState)");
    rest(&mut js);
    assert_eq!(run(&mut js, "take()"), "closed,InvalidStateError,close");
    assert_eq!(net.said.lock().unwrap().last().unwrap().what, 16);
    // Nobody hears that.
    ear(word(6, &[1], &[]));
    rest(&mut js);
    assert_eq!(run(&mut js, "take() + p.connectionState"), "closed");
}

/// With the track `t` of a microphone in the stream `s`.
fn with_sound(js: &mut JsRuntime) {
    run(js, "var s, t; navigator.mediaDevices.getUserMedia({ audio: true }).then((v) => { s = v; [t] = v.getTracks() })");
    rest(js);
    js.permission_answered(1, Some(""));
    rest(js);
    run(js, "var p = new RTCPeerConnection(); p.onnegotiationneeded = () => note('needed');
        p.ontrack = (e) => note([e.track.kind, e.track.muted, e.streams.length, e.streams[0].id, e.transceiver.mid, e.receiver.track === e.track].join('|'));");
}

#[test]
fn sound_goes_both_ways() {
    let (mut js, net) = open();
    with_sound(&mut js);
    run(&mut js, "var sender = p.addTrack(t, s); p.setLocalDescription().catch(sorry); note(p.getTransceivers()[0].mid)");
    rest(&mut js);
    assert_eq!(run(&mut js, "take() + p.getTransceivers()[0].mid + (sender.track === t)"), "m0true");
    {
        let said = net.said.lock().unwrap();
        let offer = said.iter().find(|w| w.what == 4).unwrap();
        assert_eq!(offer.numbers, [0, 0, 1, 0, 1, 1, 0]);
        assert_eq!((offer.texts.len(), offer.texts[0].as_str(), offer.texts[1].len(), offer.texts[2].len()), (3, "", 36, 36));
    }
    run(&mut js, "p.setRemoteDescription({ type: 'answer', sdp: 'm=audio' }).then(() => note(p.getTransceivers()[0].currentDirection), sorry)");
    rest(&mut js);
    assert_eq!(run(&mut js, "take()"), "audio|true|1|their-stream|m0|true,sendrecv");
    let wire = net.wires.lock().unwrap().pop().unwrap();
    assert_eq!((wire.mid.as_str(), wire.track, wire.receives, wire.limits.len(), wire.limits[0].active), ("m0", 1, true, 1, true));
    run(&mut js, "p.getReceivers()[0].track.onunmute = () => note('heard')");
    let (_, ear) = net.tracks.lock().unwrap().pop().unwrap();
    ear(TrackNews::Muted(false));
    rest(&mut js);
    assert_eq!(run(&mut js, "take()"), "heard");

    // Less of it, nothing, and something else.
    run(&mut js, "var q = sender.getParameters(); q.encodings[0].maxBitrate = 9000; sender.setParameters(q).then(() => note('set'), sorry); sender.setParameters(q).catch(sorry)");
    rest(&mut js);
    assert_eq!((run(&mut js, "take()"), net.wires.lock().unwrap().pop().unwrap().limits[0].bits), ("set,InvalidStateError".into(), 9000));
    run(&mut js, "sender.replaceTrack(null).then(() => note(sender.track), sorry)");
    rest(&mut js);
    assert_eq!((run(&mut js, "take()"), net.wires.lock().unwrap().pop().unwrap().track), (String::new(), 0));
    run(&mut js, "sender.replaceTrack(t).then(() => { p.removeTrack(sender); note(p.getTransceivers()[0].direction) }, sorry)");
    rest(&mut js);
    assert_eq!(run(&mut js, "take()"), "recvonly,needed");
    run(&mut js, "var theirs = p.getReceivers()[0].track; p.close(); [theirs.readyState, t.readyState, p.getSenders().length].join()");
    assert_eq!(run(&mut js, "[theirs.readyState, t.readyState, p.getSenders().length].join()"), "ended,live,0");
}

#[test]
fn pictures_in_several_qualities() {
    let (mut js, net) = open();
    let wire = |js: &mut JsRuntime, answer: &str| {
        run(js, "var p = new RTCPeerConnection(); p.addTransceiver('video', { sendEncodings: [{ rid: 'l', scaleResolutionDownBy: 4 }, { rid: 'h', maxBitrate: 9e5 }] });
            p.setLocalDescription().catch(sorry)");
        rest(js);
        run(js, &format!("p.setRemoteDescription({{ type: 'answer', sdp: '{answer}' }}).catch(sorry)"));
        rest(js);
        assert_eq!(run(js, "take()"), "");
        net.wires.lock().unwrap().pop().unwrap()
    };
    let limits = |w: &lean_js::CallWire| w.limits.iter().map(|l| (l.name.clone(), l.scale, l.bits)).collect::<Vec<_>>();
    let both = wire(&mut js, "m=video 9\\r\\na=mid:m0\\r\\na=simulcast:recv l;h\\r\\n");
    assert_eq!(limits(&both), [("l".into(), 4.0, 0), ("h".into(), 1.0, 900_000)]);
    // The other side does not know what that is.
    let one = wire(&mut js, "m=video 9\\r\\na=mid:m0\\r\\n");
    assert_eq!(limits(&one), [(String::new(), 1.0, 900_000)]);
    assert_eq!(run(&mut js, "RTCRtpSender.getCapabilities('video').codecs.map((c) => c.mimeType).join()"), "video/H264");
    assert_eq!(run(&mut js, "RTCRtpReceiver.getCapabilities('video').codecs.map(c => c.mimeType).join()"), "video/H264,video/VP8");
}

#[test]
fn sound_of_who_calls() {
    let (mut js, net) = open();
    with_sound(&mut js);
    run(&mut js, "p.setRemoteDescription({ type: 'offer', sdp: 'm=audio' }).then(() => { p.addTrack(t); return p.setLocalDescription() }).then(() => note(p.getTransceivers().length + p.getTransceivers()[0].currentDirection), sorry)");
    rest(&mut js);
    assert_eq!(run(&mut js, "take()"), "audio|true|1|their-stream|m0|true,1sendrecv");
    {
        let said = net.said.lock().unwrap();
        assert_eq!(said.iter().find(|w| w.what == 6).unwrap().numbers, [1, 0, 1, 1, 0]);
        let wires = net.wires.lock().unwrap();
        assert_eq!((wires.last().unwrap().track, wires.last().unwrap().receives), (1, true));
    }
    // They say no more.
    ear_unmutes(&net);
    rest(&mut js);
    run(&mut js, "var theirs = p.getReceivers()[0].track; theirs.onmute = () => note('mute'); p.setRemoteDescription({ type: 'offer', sdp: 'quiet' }).then(() => p.setLocalDescription()).then(() => note(p.getTransceivers()[0].currentDirection), sorry)");
    rest(&mut js);
    assert_eq!(run(&mut js, "take()"), "mute,sendonly");
    run(&mut js, "p.getTransceivers()[0].stop(); note(p.getTransceivers().length)");
    rest(&mut js);
    assert_eq!(run(&mut js, "take()"), "0,needed");
    assert_eq!(net.wires.lock().unwrap().last().unwrap().track, 0);
}

fn ear_unmutes(net: &Net) {
    net.tracks.lock().unwrap().iter().for_each(|t| (t.1)(TrackNews::Muted(false)));
}

#[test]
fn a_lost_process_is_a_failed_connection() {
    let (mut js, _, ear) = connected();
    run(&mut js, "d.onerror = () => note('error')");
    ear(word(16, &[], &[]));
    rest(&mut js);
    assert_eq!(run(&mut js, "take() + p.connectionState"), "error,close,connectionstatechangefailed");
    run(&mut js, "p.createOffer().catch(sorry); try { p.createDataChannel('') } catch (e) { sorry(e) }");
    rest(&mut js);
    assert_eq!(run(&mut js, "take()"), "OperationError,OperationError");
}

#[test]
fn one_who_answers() {
    let (mut js, net) = open();
    run(&mut js, "var p = new RTCPeerConnection(); p.onnegotiationneeded = () => note('needed');
        p.addIceCandidate({ candidate: 'candidate:1 1 udp 9 192.0.2.1 9 typ host', sdpMid: '0' }).catch(sorry);
        p.createAnswer().catch(sorry); p.setRemoteDescription({ type: 'offer', sdp: 'v=0' }).then(() => note(p.signalingState));
        p.createAnswer().then((a) => p.setLocalDescription(a)).then(() => note(p.signalingState));
        p.addIceCandidate({ candidate: 'candidate:1 1 udp 9 192.0.2.1 9 typ host', sdpMid: '0' }).then(() => note('way'))");
    rest(&mut js);
    assert_eq!(run(&mut js, "take()"), "InvalidStateError,InvalidStateError,have-remote-offer,way,stable");
    assert!(net.said.lock().unwrap().iter().any(|w| w.what == 8));
}

#[test]
fn nonsense_is_refused_and_costs_nothing() {
    let (mut js, net) = open();
    check(&mut js, &[
        ("var nameOf = (f) => { try { f(); return 'ok' } catch (e) { return e.name } }; nameOf(() => RTCPeerConnection())", "TypeError"),
        ("nameOf(() => new RTCPeerConnection({ iceServers: [{ urls: 'http://a' }] }))", "SyntaxError"),
        ("nameOf(() => new RTCPeerConnection({ iceServers: [{ urls: 'turn:a' }] }))", "InvalidAccessError"),
        ("nameOf(() => new RTCPeerConnection({ iceTransportPolicy: 'none' }))", "TypeError"),
        ("nameOf(() => new RTCDataChannel())", "TypeError"),
        ("nameOf(() => new RTCIceCandidate({ candidate: '' }))", "TypeError"),
        ("nameOf(() => new RTCSessionDescription({ type: 'x' }))", "TypeError"),
        ("new RTCIceCandidate({ candidate: 'candidate:7 1 UDP 5 1.2.3.4 9 typ srflx raddr 0.0.0.0 rport 0', sdpMid: 'a' }).relatedAddress", "0.0.0.0"),
        ("nameOf(() => new RTCPeerConnection().createDataChannel('a', { negotiated: true }))", "TypeError"),
        ("nameOf(() => new RTCPeerConnection().createDataChannel('a', { maxRetransmits: 1, maxPacketLifeTime: 1 }))", "TypeError"),
        ("nameOf(() => RTCPeerConnection.prototype.close.call({}))", "TypeError"),
        ("nameOf(() => new RTCRtpSender())", "TypeError"),
        ("nameOf(() => new RTCPeerConnection().addTrack({}))", "TypeError"),
        ("nameOf(() => new RTCPeerConnection().addTransceiver('smell'))", "NotSupportedError"),
        ("nameOf(() => new RTCPeerConnection().addTransceiver('audio', { direction: 'up' }))", "TypeError"),
        ("RTCRtpSender.getCapabilities('audio').codecs[0].mimeType + RTCRtpReceiver.getCapabilities('x')", "audio/opusnull"),
        ("[new RTCPeerConnection().localDescription, new RTCPeerConnection().getSenders().length].join()", ",0"),
    ]);
    // No process was asked for.
    assert!(net.ears.lock().unwrap().is_empty());
    // A page that changes what everything is made of learns nothing and breaks nothing.
    run(&mut js, "for (const k of ['push', 'shift', 'map', 'filter']) Array.prototype[k] = () => { note('seen') };
        Array.prototype[Symbol.iterator] = () => { note('seen') }; Promise.prototype.then = () => { note('seen') };
        var p = new RTCPeerConnection(); p.createDataChannel('a'); p.onsignalingstatechange = () => note(p.signalingState); p.setLocalDescription();");
    rest(&mut js);
    assert_eq!(run(&mut js, "got[0] + got.length"), "have-local-offer1");
}

#[test]
fn candidates_use_kept_methods_and_private_parts() {
    let (mut js, _) = open();
    let got = run(&mut js, r#"
        const Candidate = RTCIceCandidate, Peer = RTCPeerConnection;
        const fail = () => { throw Error('intercepted') };
        String.prototype.split = String.prototype.slice = String.prototype.toLowerCase = String.prototype.indexOf = fail;
        Object.defineProperty(Object.prototype, 'parts', { get: fail });
        new Peer({ iceServers: [{ urls: 'STUN:a.example' }] });
        const c = new Candidate({ candidate: 'candidate:7 1 UDP 5 1.2.3.4 9 typ host', sdpMid: 'a' });
        c.foundation + c.protocol + new Candidate({ sdpMid: 'a' }).foundation
    "#);
    assert_eq!(got, "7udpnull");
}

#[test]
fn sending_video_only_offers_the_encoder() {
    let (mut js, net) = open();
    run(
        &mut js,
        "var p=new RTCPeerConnection(); p.addTransceiver('video'); p.createOffer().catch(sorry)",
    );
    rest(&mut js);
    let said = net.said.lock().unwrap();
    assert_eq!(
        said.iter().find(|w| w.what == 4).unwrap().numbers,
        [0, 0, 1, 1, 1, 1, 0, 1, 2]
    );
}

#[test]
fn receiving_without_preferences_preserves_transport_order() {
    for reset in ["", "v.setCodecPreferences(RTCRtpReceiver.getCapabilities('video').codecs); v.setCodecPreferences([]);"] {
        let (mut js, net) = open();
        run(&mut js, "var p=new RTCPeerConnection(), v=p.addTransceiver('video',{direction:'recvonly'})");
        if !reset.is_empty() {
            run(&mut js, reset);
        }
        run(&mut js, "p.createOffer().catch(sorry)");
        rest(&mut js);
        let said = net.said.lock().unwrap();
        assert_eq!(
            said.iter().find(|w| w.what == 4).unwrap().numbers,
            [0, 0, 1, 1, 0, 1, 0, 0]
        );
    }
}

#[test]
fn video_preferences_are_copied_and_validated() {
    let (mut js, net) = open();
    run(&mut js, "var p = new RTCPeerConnection(), v = p.addTransceiver('video', {direction:'recvonly'}), codecs = RTCRtpReceiver.getCapabilities('video').codecs.reverse(); v.setCodecPreferences(codecs); codecs.reverse()");
    assert_eq!(run(&mut js, "try { v.setCodecPreferences(RTCRtpSender.getCapabilities('audio').codecs) } catch(e) { e.name }"), "InvalidModificationError");
    run(&mut js, "p.createOffer().catch(sorry)");
    rest(&mut js);
    let said = net.said.lock().unwrap();
    assert_eq!(said.iter().find(|w| w.what == 4).unwrap().numbers, [0, 0, 1, 1, 0, 1, 0, 2, 1, 2]);
}
