//! `RTCPeerConnection` against a host that plays the process with the network.

#[macro_use]
mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{check, run};
use lean_js::{CallEar, CallHost, CallLine, CallWord, JsConfig, JsError, JsHost, JsRuntime, LogLevel};

/// All that was said, and who hears the answers.
#[derive(Default)]
struct Net {
    said: Mutex<Vec<CallWord>>,
    ears: Mutex<Vec<Arc<CallEar>>>,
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
    fn send(&self, said: CallWord) -> bool {
        let what = said.what;
        self.net.said.lock().unwrap().push(said);
        match what {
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
    fn call_host(&mut self) -> Option<Arc<dyn CallHost>> {
        Some(Arc::new(Way(self.0.clone())))
    }
}

fn open() -> (JsRuntime, Arc<Net>) {
    let net = Arc::<Net>::default();
    let doc = lean_dom::parse_html(b"<p>", None);
    let mut js = JsRuntime::new(JsConfig::default(), Box::new(Host(net.clone())), doc, "https://example.com/").unwrap();
    run(&mut js, "var got = [], note = (v) => { got[got.length] = v }, sorry = (e) => note(e.name), take = () => { const all = got.join(); got = []; return all };");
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
        ("'addTrack' in RTCPeerConnection.prototype", "false"),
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
