//! STUN and TURN towards a server (RFC 8489, 8656), by UDP or a stream: how this machine looks from outside, and
//! an address there whose packets the server passes on. Between the two sides of a call, STUN is
//! the work of `str0m`.
//!
//! No socket and no clock is used here: what is to be sent waits in [`Turn::out`]. The server may
//! say whatever it wants; what does not answer a question of ours, by its random number, counts for
//! nothing, and of a server with a password also what is not signed.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::{Duration, Instant};

use ring::hmac;

use crate::words::Reach;

const COOKIE: u32 = 0x2112_A442;
const BINDING: u16 = 0x0001;
const ALLOCATE: u16 = 0x0003;
const REFRESH: u16 = 0x0004;
const PERMIT: u16 = 0x0008;
const SEND: u16 = 0x0016;
const DATA: u16 = 0x0017;
const GOOD: u16 = 0x0100;
const BAD: u16 = 0x0110;

const MAPPED: u16 = 0x0001;
const USERNAME: u16 = 0x0006;
const SIGNED: u16 = 0x0008;
const ERROR: u16 = 0x0009;
const LIFETIME: u16 = 0x000D;
const PEER: u16 = 0x0012;
const PAYLOAD: u16 = 0x0013;
const REALM: u16 = 0x0014;
const NONCE: u16 = 0x0015;
const RELAYED: u16 = 0x0016;
const TRANSPORT: u16 = 0x0019;
const XOR_MAPPED: u16 = 0x0020;

/// How often a question is sent, and how long after the first one it is sent again; then twice as long.
const TRIES: u32 = 7;
const AGAIN: Duration = Duration::from_millis(500);
/// What the server is asked to keep, and how long before the end it is asked again.
const KEPT: u32 = 600;
const EARLY: Duration = Duration::from_secs(60);
/// A permission lasts five minutes.
const PERMITTED: Duration = Duration::from_secs(240);
/// Most addresses that packets are passed on to.
const MAX_PEERS: usize = 256;
/// Questions that wait for their answers.
const MAX_ASKED: usize = 32;
const MAX_WORD: usize = 763;

type Id = [u8; 12];

/// Random bytes; the numbers of questions must not be guessed.
fn random() -> Option<Id> {
    let mut id = Id::default();
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut id).ok()?;
    Some(id)
}

/// A message being written.
struct Message(Vec<u8>);

impl Message {
    fn new(kind: u16, id: &Id) -> Message {
        let mut bytes = Vec::with_capacity(128);
        bytes.extend(kind.to_be_bytes());
        bytes.extend([0, 0]);
        bytes.extend(COOKIE.to_be_bytes());
        bytes.extend(id);
        Message(bytes)
    }

    fn put(&mut self, kind: u16, value: &[u8]) {
        self.0.extend(kind.to_be_bytes());
        self.0.extend((value.len() as u16).to_be_bytes());
        self.0.extend(value);
        self.0.resize(self.0.len().next_multiple_of(4), 0);
        self.measure(0);
    }

    /// Writes the length, with so much that is still to come.
    fn measure(&mut self, more: usize) {
        let length = ((self.0.len() + more).saturating_sub(20) as u16).to_be_bytes();
        if let Some(place) = self.0.get_mut(2..4) {
            place.copy_from_slice(&length);
        }
    }

    fn put_address(&mut self, kind: u16, at: SocketAddr, id: &Id) {
        let mut value = vec![0, if at.is_ipv4() { 1 } else { 2 }];
        value.extend((at.port() ^ (COOKIE >> 16) as u16).to_be_bytes());
        let mask = mask(id);
        match at.ip() {
            IpAddr::V4(ip) => value.extend(ip.octets().iter().zip(mask).map(|(a, b)| a ^ b)),
            IpAddr::V6(ip) => value.extend(ip.octets().iter().zip(mask).map(|(a, b)| a ^ b)),
        }
        self.put(kind, &value);
    }

    fn sign(mut self, key: &[u8]) -> Vec<u8> {
        self.measure(24);
        let tag = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, key), &self.0);
        self.put(SIGNED, tag.as_ref());
        self.0
    }
}

fn mask(id: &Id) -> [u8; 16] {
    let mut mask = [0; 16];
    let (head, rest) = mask.split_at_mut(4);
    head.copy_from_slice(&COOKIE.to_be_bytes());
    rest.copy_from_slice(id);
    mask
}

/// One that has arrived.
struct Heard<'a> {
    kind: u16,
    id: Id,
    bytes: &'a [u8],
}

impl<'a> Heard<'a> {
    fn read(bytes: &'a [u8]) -> Option<Heard<'a>> {
        let (head, body) = bytes.split_first_chunk::<20>()?;
        let kind = u16::from_be_bytes([head[0], head[1]]);
        let length = usize::from(u16::from_be_bytes([head[2], head[3]]));
        let mut id = Id::default();
        id.copy_from_slice(&head[8..]);
        let fits = kind < 0x4000 && length == body.len() && length.is_multiple_of(4) && head[4..8] == COOKIE.to_be_bytes();
        fits.then_some(Heard { kind, id, bytes })
    }

    /// What it has, each with its place in the message.
    fn values(&self) -> impl Iterator<Item = (u16, &'a [u8], usize)> + 'a {
        let (bytes, mut at) = (self.bytes, 20);
        std::iter::from_fn(move || {
            let (head, rest) = bytes.get(at..)?.split_first_chunk::<4>()?;
            let length = usize::from(u16::from_be_bytes([head[2], head[3]]));
            let value = rest.get(..length)?;
            let place = at;
            at += 4 + length.next_multiple_of(4);
            Some((u16::from_be_bytes([head[0], head[1]]), value, place))
        })
    }

    fn get(&self, kind: u16) -> Option<&'a [u8]> {
        self.values().find(|v| v.0 == kind).map(|v| v.1)
    }

    fn text(&self, kind: u16) -> Option<Vec<u8>> {
        self.get(kind).filter(|v| v.len() <= MAX_WORD).map(<[u8]>::to_vec)
    }

    fn address(&self, kind: u16) -> Option<SocketAddr> {
        let is_open = kind == MAPPED;
        let ([_, family, a, b], ip) = self.get(kind)?.split_first_chunk::<4>()?;
        let mask = if is_open { [0; 16] } else { mask(&self.id) };
        let port = u16::from_be_bytes([*a, *b]) ^ u16::from_be_bytes([mask[0], mask[1]]);
        let ip: IpAddr = match family {
            1 => {
                let ip = <[u8; 4]>::try_from(ip).ok()?;
                Ipv4Addr::from(std::array::from_fn::<u8, 4, _>(|i| ip[i] ^ mask[i])).into()
            }
            2 => {
                let ip = <[u8; 16]>::try_from(ip).ok()?;
                Ipv6Addr::from(std::array::from_fn::<u8, 16, _>(|i| ip[i] ^ mask[i])).into()
            }
            _ => return None,
        };
        Some(SocketAddr::new(ip, port))
    }

    fn error(&self) -> u32 {
        self.get(ERROR).and_then(|v| Some(u32::from(*v.get(2)? & 7) * 100 + u32::from(*v.get(3)?))).unwrap_or(0)
    }

    /// Whether it was signed with this key.
    fn is_signed(&self, key: &[u8]) -> bool {
        let Some((_, tag, at)) = self.values().find(|v| v.0 == SIGNED) else { return false };
        // The length counts up to the signature.
        let mut signed = self.bytes.get(..at).unwrap_or_default().to_vec();
        let length = ((at + 24).saturating_sub(20) as u16).to_be_bytes();
        if let Some(place) = signed.get_mut(2..4) {
            place.copy_from_slice(&length);
        }
        hmac::verify(&hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, key), &signed, tag).is_ok()
    }
}

/// What has come of a packet of the server.
#[derive(Debug, PartialEq, Eq)]
pub enum Got {
    /// Nothing to know.
    Nothing,
    /// This is how the socket looks from outside.
    Mapped(SocketAddr),
    /// The server has an address for us, and this is how the socket looks from there.
    Relay(SocketAddr, SocketAddr),
    /// It has passed this on from there.
    Data(SocketAddr, Vec<u8>),
    /// It does not work.
    Failed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum What {
    Binding,
    Allocate,
    Refresh,
    Permit(IpAddr),
}

struct Asked {
    id: Id,
    what: What,
    bytes: Vec<u8>,
    tries: u32,
    next: Instant,
}

/// One server.
pub struct Turn {
    /// Where it is.
    pub server: Reach,
    /// What is to be sent to it.
    pub out: Vec<Vec<u8>>,
    login: Option<(String, String)>,
    /// Once the server has said its realm.
    key: Option<[u8; 16]>,
    realm: Vec<u8>,
    nonce: Vec<u8>,
    /// How often in a row it has wanted another nonce.
    refused: u32,
    /// The address there.
    pub relay: Option<SocketAddr>,
    asked: Vec<Asked>,
    /// Until when packets are passed on to these.
    permitted: HashMap<IpAddr, Instant>,
    refresh: Option<Instant>,
    is_over: bool,
    /// Of a stream: the beginning of a message.
    part: Vec<u8>,
}

impl Turn {
    /// Asks the server at once. Without a login only how the socket looks from outside.
    pub fn new(server: SocketAddr, login: Option<(String, String)>, now: Instant) -> Turn {
        Turn::at(Reach::Udp(server), login, now)
    }

    /// The same, wherever it is.
    pub fn at(server: Reach, login: Option<(String, String)>, now: Instant) -> Turn {
        let login = login.filter(|l| l.0.len() <= 512);
        let mut turn = Turn {
            server,
            out: Vec::new(),
            key: None,
            realm: Vec::new(),
            nonce: Vec::new(),
            refused: 0,
            relay: None,
            asked: Vec::new(),
            permitted: HashMap::new(),
            refresh: None,
            is_over: false,
            part: Vec::new(),
            login,
        };
        turn.ask(if turn.login.is_some() { What::Allocate } else { What::Binding }, now);
        turn
    }

    /// Whether the first answer is still to come.
    pub fn is_waiting(&self) -> bool {
        self.asked.iter().any(|a| matches!(a.what, What::Binding | What::Allocate))
    }

    fn ask(&mut self, what: What, now: Instant) {
        let Some(id) = random().filter(|_| self.asked.len() < MAX_ASKED) else { return };
        let kind = match what {
            What::Binding => BINDING,
            What::Allocate => ALLOCATE,
            What::Refresh => REFRESH,
            What::Permit(_) => PERMIT,
        };
        let mut message = Message::new(kind, &id);
        match what {
            What::Binding => {}
            What::Allocate => {
                // By UDP.
                message.put(TRANSPORT, &[17, 0, 0, 0]);
                message.put(LIFETIME, &KEPT.to_be_bytes());
            }
            What::Refresh => message.put(LIFETIME, &KEPT.to_be_bytes()),
            What::Permit(ip) => message.put_address(PEER, SocketAddr::new(ip, 0), &id),
        }
        let bytes = self.finish(message);
        self.out.push(bytes.clone());
        self.asked.push(Asked { id, what, bytes, tries: 1, next: now + AGAIN });
    }

    fn finish(&self, mut message: Message) -> Vec<u8> {
        let (Some((user, _)), Some(key)) = (&self.login, &self.key) else { return message.0 };
        message.put(USERNAME, user.as_bytes());
        message.put(REALM, &self.realm);
        message.put(NONCE, &self.nonce);
        message.sign(key)
    }

    /// Cuts what has come by a stream into messages; the rest waits. `None` if it is nothing that such a server says.
    pub fn cut(&mut self, bytes: &[u8]) -> Option<Vec<Vec<u8>>> {
        self.part.extend_from_slice(bytes);
        let (mut all, mut at) = (Vec::new(), 0);
        while let Some([a, _, c, d]) = self.part.get(at..at + 4) {
            // The other kind has a channel, and none was asked for.
            if a & 0xC0 != 0 {
                return None;
            }
            let end = at + 20 + usize::from(u16::from_be_bytes([*c, *d]));
            let Some(message) = self.part.get(at..end) else { break };
            all.push(message.to_vec());
            at = end;
        }
        self.part.drain(..at);
        Some(all)
    }

    /// Something from the address of the server.
    pub fn receive(&mut self, bytes: &[u8], now: Instant) -> Got {
        let Some(heard) = Heard::read(bytes) else { return Got::Nothing };
        if heard.kind == DATA {
            let (Some(from), Some(data)) = (heard.address(PEER), heard.get(PAYLOAD)) else { return Got::Nothing };
            // Only from where something was sent to: else anybody could reach the parsers.
            let known = self.relay.is_some() && self.permitted.contains_key(&from.ip());
            return if known { Got::Data(from, data.to_vec()) } else { Got::Nothing };
        }
        let Some(at) = self.asked.iter().position(|a| a.id == heard.id) else { return Got::Nothing };
        if heard.kind & !BAD & 0x3EEF != match self.asked[at].what {
            What::Binding => BINDING,
            What::Allocate => ALLOCATE,
            What::Refresh => REFRESH,
            What::Permit(_) => PERMIT,
        } {
            return Got::Nothing;
        }
        match heard.kind & BAD {
            GOOD => {
                if self.key.is_some_and(|key| !heard.is_signed(&key)) {
                    return Got::Nothing;
                }
                let Asked { what, .. } = self.asked.swap_remove(at);
                self.refused = 0;
                self.done(what, &heard, now)
            }
            BAD => {
                let Asked { what, .. } = self.asked.swap_remove(at);
                self.denied(what, &heard, now)
            }
            _ => Got::Nothing,
        }
    }

    fn done(&mut self, what: What, heard: &Heard<'_>, now: Instant) -> Got {
        let mapped = heard.address(XOR_MAPPED).or_else(|| heard.address(MAPPED));
        match what {
            What::Binding => return mapped.map_or(Got::Failed, Got::Mapped),
            What::Allocate | What::Refresh => {
                let kept = heard.get(LIFETIME).and_then(|v| Some(u32::from_be_bytes(v.try_into().ok()?))).unwrap_or(KEPT);
                let kept = Duration::from_secs(u64::from(kept.clamp(120, 3600)));
                self.refresh = Some(now + kept - EARLY);
                if what == What::Allocate {
                    let relay = heard.address(RELAYED).filter(|a| a.port() != 0 && !a.ip().is_unspecified());
                    let (Some(relay), Some(mapped)) = (relay, mapped) else { return self.fail() };
                    self.relay = Some(relay);
                    return Got::Relay(relay, mapped);
                }
            }
            What::Permit(ip) => {
                self.permitted.insert(ip, now + PERMITTED);
            }
        }
        Got::Nothing
    }

    /// It does not work any more.
    pub fn fail(&mut self) -> Got {
        (self.is_over, self.relay, self.refresh) = (true, None, None);
        self.asked.clear();
        Got::Failed
    }

    fn denied(&mut self, what: What, heard: &Heard<'_>, now: Instant) -> Got {
        // It wants a login, or its nonce is too old. Not without end.
        self.refused += 1;
        let (realm, nonce) = (heard.text(REALM), heard.text(NONCE));
        match (heard.error(), &self.login) {
            (401 | 438, Some((user, password))) if self.refused <= 3 => {
                let Some(nonce) = nonce else { return self.fail() };
                self.nonce = nonce;
                if let Some(realm) = realm {
                    self.realm = realm;
                }
                let secret = [user.as_bytes(), b":", &self.realm, b":", password.as_bytes()].concat();
                self.key = Some(md5(&secret));
                self.ask(what, now);
                Got::Nothing
            }
            _ if matches!(what, What::Permit(_)) => Got::Nothing,
            _ => self.fail(),
        }
    }

    /// Has the server send something there. What comes before that is permitted is lost, as on
    /// any network.
    pub fn send(&mut self, to: SocketAddr, data: &[u8], now: Instant) {
        if self.relay.is_none() || data.len() > 2000 {
            return;
        }
        match self.permitted.get(&to.ip()) {
            Some(until) if *until > now => {}
            known => {
                let has_room = known.is_some() || self.permitted.len() < MAX_PEERS;
                let permit = What::Permit(to.ip());
                if has_room && !self.asked.iter().any(|a| a.what == permit) {
                    self.ask(permit, now);
                }
                // An old one lasts a minute longer than is counted here.
                if !self.permitted.contains_key(&to.ip()) {
                    return;
                }
            }
        }
        let Some(id) = random() else { return };
        let mut message = Message::new(SEND, &id);
        message.put_address(PEER, to, &id);
        message.put(PAYLOAD, data);
        self.out.push(message.0);
    }

    /// When [`Turn::tick`] has something to do.
    pub fn next(&self) -> Option<Instant> {
        self.asked.iter().map(|a| a.next).chain(self.refresh).min()
    }

    /// Asks again what has got no answer. Returns [`Got::Failed`] if the server is not there.
    pub fn tick(&mut self, now: Instant) -> Got {
        if self.refresh.is_some_and(|at| at <= now) {
            self.refresh = None;
            self.ask(What::Refresh, now);
        }
        let mut lost = false;
        for asked in self.asked.iter_mut().filter(|a| a.next <= now) {
            if asked.tries >= TRIES {
                lost |= !matches!(asked.what, What::Permit(_));
                // Taken out below.
                asked.tries = u32::MAX;
                continue;
            }
            asked.next = now + AGAIN * 2u32.pow(asked.tries.min(TRIES));
            asked.tries += 1;
            // Nothing is lost on a stream, but the time for the answer is the same.
            if matches!(self.server, Reach::Udp(_)) {
                self.out.push(asked.bytes.clone());
            }
        }
        self.asked.retain(|a| a.tries != u32::MAX);
        if lost { self.fail() } else { Got::Nothing }
    }

    /// Whether it has failed.
    pub fn is_over(&self) -> bool {
        self.is_over
    }

    /// Tells the server that nobody needs the address any more.
    pub fn end(&mut self) {
        let Some(id) = random().filter(|_| self.relay.is_some()) else { return };
        let mut message = Message::new(REFRESH, &id);
        message.put(LIFETIME, &[0; 4]);
        let bytes = self.finish(message);
        self.out.push(bytes);
    }
}

/// MD5 (RFC 1321), which TURN makes its key with. Not for anything else.
fn md5(data: &[u8]) -> [u8; 16] {
    const TURNS: [[u32; 4]; 4] = [[7, 12, 17, 22], [5, 9, 14, 20], [4, 11, 16, 23], [6, 10, 15, 21]];
    let mut state = [0x6745_2301u32, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476];
    let mut all = data.to_vec();
    all.push(0x80);
    while all.len() % 64 != 56 {
        all.push(0);
    }
    all.extend((data.len() as u64).wrapping_mul(8).to_le_bytes());
    for block in all.as_chunks::<64>().0 {
        let word = |i: usize| u32::from_le_bytes(std::array::from_fn(|k| block[4 * i + k]));
        let [mut a, mut b, mut c, mut d] = state;
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let constant = (((i + 1) as f64).sin().abs() * 4_294_967_296.0) as u32;
            let sum = a.wrapping_add(f).wrapping_add(constant).wrapping_add(word(g));
            (a, d, c) = (d, c, b);
            b = b.wrapping_add(sum.rotate_left(TURNS[i / 16][i % 4]));
        }
        for (s, v) in state.iter_mut().zip([a, b, c, d]) {
            *s = s.wrapping_add(v);
        }
    }
    let mut out = [0; 16];
    for (place, s) in out.as_chunks_mut::<4>().0.iter_mut().zip(state) {
        *place = s.to_le_bytes();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn md5_is_that_of_the_rfc() {
        assert_eq!(hex(&md5(b"")), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(hex(&md5(b"message digest")), "f96b697d7cb7938d525a2f31aaf161d0");
        assert_eq!(hex(&md5(&b"1234567890".repeat(8))), "57edf4a22be3c955ac49da2e2107b67a");
    }

    /// Plays the server: answers the last question.
    fn answer(turn: &mut Turn, kind: u16, key: Option<&[u8]>, now: Instant, fill: impl Fn(&mut Message, &Id)) -> Got {
        let asked = turn.out.pop().unwrap();
        let id = Heard::read(&asked).unwrap().id;
        let mut message = Message::new(u16::from_be_bytes([asked[0], asked[1]]) | kind, &id);
        fill(&mut message, &id);
        let bytes = match key {
            Some(key) => message.sign(key),
            None => message.0,
        };
        turn.receive(&bytes, now)
    }

    #[test]
    fn a_server_says_how_the_socket_looks() {
        let (now, seen) = (Instant::now(), "[2001:db8::7]:4000".parse().unwrap());
        let mut turn = Turn::new("192.0.2.1:3478".parse().unwrap(), None, now);
        assert!(turn.is_waiting());
        assert_eq!(answer(&mut turn, GOOD, None, now, |m, id| m.put_address(XOR_MAPPED, seen, id)), Got::Mapped(seen));
        assert!(!turn.is_waiting() && turn.next().is_none());
    }

    #[test]
    fn a_server_passes_on_after_the_login() {
        let now = Instant::now();
        let (relay, seen, peer): (SocketAddr, SocketAddr, SocketAddr) =
            ("198.51.100.1:5000".parse().unwrap(), "203.0.113.9:6000".parse().unwrap(), "192.0.2.77:7000".parse().unwrap());
        let mut turn = Turn::new("192.0.2.1:3478".parse().unwrap(), Some(("user".into(), "pass".into())), now);
        let refuse = |m: &mut Message, _: &Id| {
            m.put(ERROR, &[0, 0, 4, 1]);
            m.put(REALM, b"realm");
            m.put(NONCE, b"nonce");
        };
        assert_eq!(answer(&mut turn, BAD, None, now, refuse), Got::Nothing);
        let key = md5(b"user:realm:pass");
        assert!(Heard::read(turn.out.last().unwrap()).unwrap().is_signed(&key));
        let good = |m: &mut Message, id: &Id| {
            m.put_address(RELAYED, relay, id);
            m.put_address(XOR_MAPPED, seen, id);
        };
        // Without a signature it is from somebody else.
        let again = turn.out.clone();
        assert_eq!(answer(&mut turn, GOOD, None, now, good), Got::Nothing);
        turn.out = again;
        assert_eq!(answer(&mut turn, GOOD, Some(&key), now, good), Got::Relay(relay, seen));

        // The first packet asks for the permission and is lost.
        turn.send(peer, b"one", now);
        assert_eq!(turn.out.len(), 1);
        assert_eq!(answer(&mut turn, GOOD, Some(&key), now, |_, _| {}), Got::Nothing);
        turn.send(peer, b"two", now);
        let sent = turn.out.pop().unwrap();
        let heard = Heard::read(&sent).unwrap();
        assert_eq!((heard.kind, heard.address(PEER), heard.get(PAYLOAD)), (SEND, Some(peer), Some(&b"two"[..])));
        let data = |from| {
            let mut message = Message::new(DATA, &[1; 12]);
            message.put_address(PEER, from, &[1; 12]);
            message.put(PAYLOAD, b"three");
            message.0
        };
        assert_eq!(turn.receive(&data(peer), now), Got::Data(peer, b"three".to_vec()));
        assert_eq!(turn.receive(&data(seen), now), Got::Nothing);
        turn.end();
        assert_eq!(turn.out.len(), 1);
    }

    #[test]
    fn it_gives_up_and_is_not_led_in_circles() {
        let now = Instant::now();
        let mut turn = Turn::new("192.0.2.1:3478".parse().unwrap(), None, now);
        let mut last = Got::Nothing;
        while let Some(at) = turn.next() {
            last = turn.tick(at);
        }
        assert_eq!((last, turn.out.len()), (Got::Failed, TRIES as usize));
        let mut turn = Turn::new("192.0.2.1:3478".parse().unwrap(), Some(("u".into(), "p".into())), now);
        let refuse = |m: &mut Message, _: &Id| {
            m.put(ERROR, &[0, 0, 4, 38]);
            m.put(REALM, b"r");
            m.put(NONCE, b"n");
        };
        let mut rounds = 0;
        while answer(&mut turn, BAD, None, now, refuse) == Got::Nothing {
            rounds += 1;
            assert!(rounds < 10);
        }
        assert!(turn.is_over());
    }

    #[test]
    fn a_stream_is_cut_into_messages() {
        let now = Instant::now();
        let mut turn = Turn::at(Reach::Stream(1), Some(("u".into(), "p".into())), now);
        let mut one = Message::new(DATA, &[1; 12]);
        one.put(PAYLOAD, b"abc");
        let (one, two) = (one.0, Message::new(DATA, &[2; 12]).0);
        let all = [&one[..], &two].concat();
        for cut in 0..all.len() {
            let mut got = turn.cut(&all[..cut]).unwrap();
            got.extend(turn.cut(&all[cut..]).unwrap());
            assert_eq!(got, [one.clone(), two.clone()]);
        }
        // It is asked once.
        turn.out.clear();
        assert_eq!(turn.tick(now + AGAIN), Got::Nothing);
        assert!(turn.out.is_empty());
        assert_eq!(turn.cut(b"HTTP/1.1 400"), None);
    }

    #[test]
    fn damaged_messages_are_nothing() {
        let now = Instant::now();
        let mut message = Message::new(DATA, &[1; 12]);
        message.put_address(PEER, "192.0.2.1:1".parse().unwrap(), &[1; 12]);
        message.put(PAYLOAD, b"abc");
        let bytes = message.0;
        let mut turn = Turn::new("192.0.2.1:3478".parse().unwrap(), None, now);
        for cut in 0..bytes.len() {
            assert_eq!(turn.receive(&bytes[..cut], now), Got::Nothing);
        }
        for at in 0..bytes.len() {
            let mut other = bytes.clone();
            other[at] ^= 0xff;
            turn.receive(&other, now);
        }
    }
}
