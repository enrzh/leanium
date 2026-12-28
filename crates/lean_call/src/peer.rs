//! One connection, on a thread of its own in the fenced process. `str0m` has no sockets and no
//! clock: this loop has them. After each change of an `Rtc` all that it has to say is taken out
//! before the next one, which it asks for.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::io::Read;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use lean_ipc::{Port, SendError};
use str0m::bwe::{Bitrate, BweKind};
use str0m::change::{SdpAnswer, SdpOffer, SdpPendingOffer};
use str0m::channel::{ChannelConfig, ChannelId, Reliability};
use str0m::format::Codec as Coded;
use str0m::media::{Direction, Frequency, KeyframeRequestKind, MediaKind, MediaTime, Mid, Rid, Simulcast, SimulcastLayer};
use str0m::net::{Protocol, Receive};
use str0m::stats::{MediaEgressStats, MediaIngressStats, PeerStats};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc};

use crate::inbox::Inbox;
use crate::sdp::{self, Mids};
use crate::turn::{Got, Turn};
use crate::words::{Channel, Codec, Frame, Kind, Line, News, Order, Reach, Server, State, MAX_MESSAGE, MAX_PART};

/// How long the browser may not read.
const PATIENCE: Duration = Duration::from_secs(10);
/// Nothing is longer on a network.
const PACKET: usize = 2048;
/// Packets that are read of a socket before anything else has its turn.
const AT_ONCE: usize = 64;
/// Messages for the other side that wait. The page is told to hold back far earlier.
const MAX_WAITING: usize = 32 << 20;
/// Charge each completed message once, including an empty one.
const MESSAGE_COST: usize = std::mem::size_of::<(u32, bool, Vec<u8>)>();

/// Most channels.
const MAX_CHANNELS: usize = 1024;
/// Without a packet for so long after it was missed, a connection has failed.
const SILENCE: Duration = Duration::from_secs(15);
/// So long nothing is waited for at most.
const LONG: Duration = Duration::from_secs(3600);

fn reserve_part(queued: usize, bytes: usize, last: bool) -> Option<usize> {
    let cost = if last { MESSAGE_COST } else { 0 };
    queued.checked_add(bytes)?.checked_add(cost).filter(|n| *n <= MAX_WAITING)
}

/// The way to the browser.
pub(crate) struct Voice {
    pub port: Port,
    pub about: u64,
}

impl Voice {
    /// `false` if nobody listens any more.
    pub fn say(&self, news: News) -> bool {
        let word: lean_ipc::FromHelper<_> = lean_ipc::control::Sent::Own(news.word());
        loop {
            match self.port.send(self.about, &word) {
                Err(SendError::Full) if self.port.flush(PATIENCE) => {}
                sent => return sent.is_ok(),
            }
        }
    }
}

struct Socket {
    udp: UdpSocket,
    at: SocketAddr,
}

/// An offer of this side that has no answer yet.
enum Pending {
    Offer(SdpPendingOffer),
    /// There was nothing new in it.
    Same,
}

struct Peer {
    rtc: Rtc,
    voice: Voice,
    relayed: bool,
    shown: bool,
    /// Whether nothing has been agreed on.
    fresh: bool,
    pending: Option<Pending>,
    /// What that offer was made of, and the names of its media.
    wished: Option<(bool, Vec<Line>, Vec<String>)>,
    /// Since when nothing comes.
    silent: Option<Instant>,
    mids: Mids,
    /// The last offer or answer of this side, by `str0m`.
    text: String,
    sockets: Vec<Socket>,
    /// With the number of the socket.
    servers: Vec<(usize, Turn)>,
    known: Option<Vec<Server>>,
    gathers: bool,
    gathered: bool,
    /// Ways to this side, and as script knows them.
    ways: Vec<(Candidate, String)>,
    /// The session has a medium for data.
    data: bool,
    /// Those that wait for that.
    waiting: Vec<Channel>,
    /// The one that the offer under way has. The others follow without an offer.
    offered: Option<(u32, ChannelId)>,
    /// Agreed numbers that were in an offer without an answer: `str0m` does not take them again.
    spent: Vec<u16>,
    channels: Vec<(u32, ChannelId)>,
    /// Numbers that both pages have agreed on.
    agreed: Vec<u16>,
    /// The next odd one.
    number: u32,
    /// Messages whose last part is still to come.
    parts: Vec<(u32, Vec<u8>)>,
    queue: VecDeque<(u32, bool, Vec<u8>)>,
    queued: usize,
    next: Instant,
    up: bool,
    /// The other side has told of a way. Before that there is nothing to try, whatever `str0m` says.
    tried: bool,
    over: bool,
    last: Option<PeerStats>,
    sent: Vec<MediaEgressStats>,
    received: Vec<MediaIngressStats>,
}

fn config() -> str0m::RtcConfig {
    Rtc::builder()
        .clear_codecs()
        .enable_opus(true, false)
        .enable_vp8(true)
        .enable_h264(true)
        .enable_bwe(Some(Bitrate::kbps(800)))
        // A voice cannot wait for what is lost: the browser puts packets in order itself.
        .set_reordering_size_audio(3)
        .set_stats_interval(Some(Duration::from_secs(1)))
        // Room for some of the longest messages, or one would never fit.
        .set_sctp_max_buffered_amount(4 * MAX_MESSAGE)
        .set_sctp_max_message_size(MAX_MESSAGE as u32)
}

fn direction(line: &Line) -> Direction {
    negotiated_direction(line.sends, line.receives)
}

fn negotiated_direction(sends: bool, receives: bool) -> Direction {
    match (sends, receives) {
        (true, true) => Direction::SendRecv,
        (true, false) => Direction::SendOnly,
        (false, true) => Direction::RecvOnly,
        (false, false) => Direction::Inactive,
    }
}

fn settings(channel: &Channel) -> ChannelConfig {
    let reliability = match (channel.again, channel.lifetime) {
        (Some(retransmits), _) => Reliability::MaxRetransmits { retransmits },
        (_, Some(lifetime)) => Reliability::MaxPacketLifetime { lifetime },
        _ => Reliability::Reliable,
    };
    ChannelConfig { label: channel.label.clone(), ordered: channel.ordered, reliability, negotiated: channel.stream, protocol: channel.protocol.clone() }
}

fn coded(codec: Codec) -> (Coded, Frequency) {
    match codec {
        Codec::Opus => (Coded::Opus, Frequency::FORTY_EIGHT_KHZ),
        Codec::Vp8 => (Coded::Vp8, Frequency::NINETY_KHZ),
        Codec::H264 => (Coded::H264, Frequency::NINETY_KHZ),
        Codec::Vp9 => (Coded::Vp9, Frequency::NINETY_KHZ),
    }
}

/// The address that packets to the rest of the world leave from. Nothing is sent for that.
fn own_address(any: &str, far: &str) -> Option<IpAddr> {
    let socket = UdpSocket::bind(any).ok()?;
    socket.connect(far).ok()?;
    Some(socket.local_addr().ok()?.ip()).filter(|ip| !ip.is_unspecified())
}

/// A random name for an address, as a UUID.
fn made_up() -> Option<String> {
    let mut bytes = [0u8; 16];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut bytes).ok()?;
    bytes[6] = bytes[6] & 0x0f | 0x40;
    bytes[8] = bytes[8] & 0x3f | 0x80;
    let mut name = String::new();
    for (i, byte) in bytes.iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            name.push('-');
        }
        let _ = write!(name, "{byte:02x}");
    }
    name.push_str(".local");
    Some(name)
}

/// Runs a connection until the browser ends it.
pub(crate) fn run(voice: Voice, orders: &Inbox, mut wake: UnixStream, relayed: bool, shown: bool) {
    if wake.set_nonblocking(true).is_err() {
        return;
    }
    let now = Instant::now();
    let mut peer = Peer {
        rtc: config().build(now),
        voice,
        relayed,
        shown,
        fresh: true,
        pending: None,
        wished: None,
        silent: None,
        mids: Mids::default(),
        text: String::new(),
        sockets: Vec::new(),
        servers: Vec::new(),
        known: None,
        gathers: false,
        gathered: false,
        ways: Vec::new(),
        data: false,
        waiting: Vec::new(),
        offered: None,
        spent: Vec::new(),
        channels: Vec::new(),
        agreed: Vec::new(),
        number: 1,
        parts: Vec::new(),
        queue: VecDeque::new(),
        queued: 0,
        next: now + LONG,
        up: false,
        tried: false,
        over: false,
        last: None,
        sent: Vec::new(),
        received: Vec::new(),
    };
    loop {
        loop {
            match orders.pop() {
                Ok(Some(Order::Close)) => return peer.end(),
                Ok(Some(order)) => peer.obey(order),
                Ok(None) => break,
                Err(()) => {
                    peer.settle(false);
                    return peer.end();
                }
            }
        }
        if !peer.wait(&mut wake) {
            return peer.end();
        }
    }
}

impl Peer {
    // ----- the clock and the network -----

    /// Waits for an order, a packet or the time, and deals with the last two. `false` at the end.
    fn wait(&mut self, wake: &mut UnixStream) -> bool {
        let next = self.servers.iter().filter_map(|s| s.1.next()).chain((!self.over).then_some(self.next)).chain(self.silent.map(|at| at + SILENCE)).min();
        let patience = next.map_or(LONG, |at| at.saturating_duration_since(Instant::now()).min(LONG));
        let files: Vec<_> = std::iter::once(wake.as_fd()).chain(self.sockets.iter().map(|s| s.udp.as_fd())).collect();
        let Ok(ready) = lean_sys::wait_readable(&files, patience) else { return false };
        if ready.first() == Some(&true) {
            let mut bytes = [0; 256];
            match wake.read(&mut bytes) {
                Ok(0) => return false,
                Err(e) if !matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted) => return false,
                _ => {}
            }
        }
        for at in 0..self.sockets.len() {
            if ready.get(at + 1) == Some(&true) {
                self.read(at);
            }
        }
        let now = Instant::now();
        for at in 0..self.servers.len() {
            let Some((_, server)) = self.servers.get_mut(at) else { continue };
            if server.next().is_some_and(|next| next <= now) {
                let got = server.tick(now);
                self.got(at, got, now);
            }
        }
        if self.silent.is_some_and(|at| at + SILENCE <= now) {
            // A restart may still find another way.
            self.silent = None;
            self.voice.say(News::State(State::Failed));
        }
        if self.next <= now && !self.over {
            let done = self.rtc.handle_input(Input::Timeout(now));
            self.settle(done.is_ok());
        }
        self.pump();
        true
    }

    fn read(&mut self, at: usize) {
        let mut buffer = [0; PACKET];
        for _ in 0..AT_ONCE {
            let Some(socket) = self.sockets.get(at) else { return };
            // Errors of earlier packets are told here, too.
            let (length, from) = match socket.udp.recv_from(&mut buffer) {
                Ok(got) => got,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return,
                Err(_) => continue,
            };
            let (to, now) = (socket.at, Instant::now());
            let packet = buffer.get(..length).unwrap_or_default();
            let mut is_done = false;
            for i in 0..self.servers.len() {
                let Some((_, server)) = self.servers.get_mut(i).filter(|s| s.0 == at && s.1.server == Reach::Udp(from)) else { continue };
                let got = server.receive(packet, now);
                if got != Got::Nothing || !server.out.is_empty() {
                    is_done = true;
                    self.got(i, got, now);
                    break;
                }
            }
            if !is_done {
                self.take(from, to, packet, now);
            }
        }
    }

    /// Gives a packet to `str0m` if it belongs to this connection.
    fn take(&mut self, from: SocketAddr, to: SocketAddr, packet: &[u8], now: Instant) {
        let Ok(packet) = Receive::new(Protocol::Udp, from, to, packet) else { return };
        let input = Input::Receive(now, packet);
        if self.over || !self.rtc.accepts(&input) {
            return;
        }
        let done = self.rtc.handle_input(input);
        self.settle(done.is_ok());
    }

    /// What a server has said, and what it is to be sent.
    fn got(&mut self, at: usize, got: Got, now: Instant) {
        self.tell(at);
        let Some((socket, server)) = self.servers.get(at) else { return };
        let Some(own) = self.sockets.get(*socket).map(|s| s.at) else { return };
        let relay = server.relay;
        match got {
            Got::Data(from, bytes) => {
                if let Some(relay) = relay {
                    self.take(from, relay, &bytes, now);
                }
                return;
            }
            Got::Mapped(outside) if outside != own && !self.relayed => {
                if let Ok(way) = Candidate::server_reflexive(outside, own, Protocol::Udp) {
                    self.add_way(way, None);
                }
            }
            Got::Relay(relay, _) => {
                if let Ok(way) = Candidate::relayed(relay, own, Protocol::Udp) {
                    self.add_way(way, None);
                }
            }
            _ => {}
        }
        self.look_gathered();
    }

    /// Sends what waits for a server.
    fn tell(&mut self, at: usize) {
        let Some((socket, server)) = self.servers.get_mut(at) else { return };
        let out = std::mem::take(&mut server.out);
        match server.server {
            Reach::Stream(number) => out.into_iter().for_each(|bytes| {
                self.voice.say(News::Stream(number, bytes));
            }),
            Reach::Udp(to) => {
                if let Some(socket) = self.sockets.get(*socket) {
                    for bytes in out {
                        let _ = socket.udp.send_to(&bytes, to);
                    }
                }
            }
        }
    }

    /// Bytes of a server that is reached by a stream, or none if that is over.
    fn stream(&mut self, number: u32, bytes: Option<Vec<u8>>) {
        let Some(at) = self.servers.iter().position(|s| s.1.server == Reach::Stream(number)) else { return };
        let now = Instant::now();
        let messages = bytes.and_then(|bytes| self.servers.get_mut(at)?.1.cut(&bytes));
        let Some(messages) = messages else {
            let Some((_, server)) = self.servers.get_mut(at).filter(|s| !s.1.is_over()) else { return };
            let got = server.fail();
            return self.got(at, got, now);
        };
        for message in messages {
            let Some((_, server)) = self.servers.get_mut(at) else { return };
            let got = server.receive(&message, now);
            self.got(at, got, now);
        }
    }

    fn transmit(&mut self, from: SocketAddr, to: SocketAddr, bytes: &[u8]) {
        if let Some(socket) = self.sockets.iter().find(|s| s.at == from) {
            // A packet that cannot leave is lost, as others are.
            let _ = socket.udp.send_to(bytes, to);
        } else if let Some(at) = self.servers.iter().position(|s| s.1.relay == Some(from)) {
            if let Some((_, server)) = self.servers.get_mut(at) {
                server.send(to, bytes, Instant::now());
            }
            self.tell(at);
        }
    }

    /// Takes out all that `str0m` has to say. With `false` it has just failed.
    fn settle(&mut self, is_well: bool) {
        let mut is_well = is_well;
        while is_well && !self.over {
            match self.rtc.poll_output() {
                Ok(Output::Timeout(at)) => {
                    self.next = at;
                    return;
                }
                Ok(Output::Transmit(t)) => self.transmit(t.source, t.destination, &t.contents),
                Ok(Output::Event(event)) => self.event(event),
                Err(_) => is_well = false,
            }
        }
        if !self.over {
            self.over = true;
            self.voice.say(News::State(State::Failed));
        }
    }

    fn end(mut self) {
        if !self.over && self.rtc.close().is_ok() {
            // Says goodbye: some rounds, without waiting.
            for _ in 0..AT_ONCE {
                match self.rtc.poll_output() {
                    Ok(Output::Transmit(t)) => self.transmit(t.source, t.destination, &t.contents),
                    Ok(Output::Event(_)) => {}
                    _ => break,
                }
            }
        }
        for at in 0..self.servers.len() {
            if let Some((_, server)) = self.servers.get_mut(at) {
                server.end();
            }
            self.tell(at);
        }
    }

    // ----- what has happened -----

    fn event(&mut self, event: Event) {
        match event {
            Event::Connected => {
                self.up = true;
                self.voice.say(News::State(State::Connected));
            }
            Event::IceConnectionStateChange(state) => {
                self.silent = (state == IceConnectionState::Disconnected).then(Instant::now);
                let state = match state {
                    IceConnectionState::New => return,
                    IceConnectionState::Checking if !self.tried => return,
                    IceConnectionState::Checking => State::Checking,
                    IceConnectionState::Disconnected => State::Disconnected,
                    // Else there are no keys yet.
                    _ if self.up => State::Connected,
                    _ => return,
                };
                self.voice.say(News::State(state));
            }
            Event::ChannelOpen(id, _) => self.opened(id),
            Event::ChannelData(data) => {
                let Some(channel) = self.channels.iter().find(|c| c.1 == data.id).map(|c| c.0) else { return };
                let say = |last, bytes: &[u8]| self.voice.say(News::Data { channel, binary: data.binary, last, bytes: bytes.to_vec() });
                let mut rest = data.data.as_slice();
                while let Some((now, later)) = rest.split_at_checked(MAX_PART).filter(|p| !p.1.is_empty()) {
                    say(false, now);
                    rest = later;
                }
                say(true, rest);
            }
            Event::ChannelClose(id) => {
                if let Some(at) = self.channels.iter().position(|c| c.1 == id) {
                    let (channel, _) = self.channels.swap_remove(at);
                    self.voice.say(News::Shut(channel));
                }
            }
            Event::MediaData(data) => {
                let codec = match data.params.spec().codec {
                    Coded::Opus => Codec::Opus,
                    Coded::Vp8 => Codec::Vp8,
                    Coded::H264 => Codec::H264,
                    Coded::Vp9 => Codec::Vp9,
                    _ => return,
                };
                let Some(mid) = self.mids.outer(&data.mid).map(str::to_owned) else { return };
                if data.data.is_empty() || data.data.len() > lean_ipc::call::MAX_BYTES {
                    return;
                }
                let layer = data.rid.map(|r| r.to_string()).unwrap_or_default();
                let time = data.time.rebase(coded(codec).1).numer();
                self.voice.say(News::Frame(Frame { mid, layer, codec, time, follows: data.contiguous, bytes: data.data.to_vec() }));
            }
            Event::KeyframeRequest(wish) => {
                if let Some(mid) = self.mids.outer(&wish.mid) {
                    self.voice.say(News::WantKey(mid.to_owned(), wish.rid.map(|r| r.to_string()).unwrap_or_default()));
                }
            }
            Event::EgressBitrateEstimate(BweKind::Twcc { estimate, .. } | BweKind::Remb { estimate, .. }) => {
                self.voice.say(News::Rate(u32::try_from(estimate.as_u64()).unwrap_or(u32::MAX)));
            }
            Event::PeerStats(stats) => self.last = Some(stats),
            Event::MediaEgressStats(stats) => {
                self.sent.retain(|s| (s.mid, s.rid) != (stats.mid, stats.rid));
                self.sent.push(stats);
            }
            Event::MediaIngressStats(stats) => {
                self.received.retain(|s| (s.mid, s.rid) != (stats.mid, stats.rid));
                self.received.push(stats);
            }
            Event::Closed => {
                self.voice.say(News::State(State::Closed));
            }
            _ => {}
        }
    }

    fn opened(&mut self, id: ChannelId) {
        let stream = self.rtc.direct_api().sctp_stream_id_by_channel_id(id);
        let known = self.channels.iter().find(|c| c.1 == id).map(|c| c.0);
        let config = self.rtc.channel(id).and_then(|c| c.config().cloned()).unwrap_or_default();
        let number = match known {
            Some(number) => number,
            None if self.channels.len() >= MAX_CHANNELS => return self.rtc.direct_api().close_data_channel(id),
            None => {
                let number = self.number;
                self.number = self.number.wrapping_add(2);
                self.channels.push((number, id));
                number
            }
        };
        let (again, lifetime) = match config.reliability {
            Reliability::Reliable => (None, None),
            Reliability::MaxPacketLifetime { lifetime } => (None, Some(lifetime)),
            Reliability::MaxRetransmits { retransmits } => (Some(retransmits), None),
        };
        let stream = stream.filter(|s| *s != u16::MAX);
        self.voice.say(News::Channel(Channel { number, label: config.label, protocol: config.protocol, ordered: config.ordered, again, lifetime, stream }));
    }

    // ----- what is to be done -----

    fn obey(&mut self, order: Order) {
        if self.over {
            // Whoever asks shall not wait.
            if matches!(order, Order::Offer { .. } | Order::Answer(_) | Order::Remote { .. }) {
                self.voice.say(News::Failed("the connection has failed".into()));
            }
            return;
        }
        match order {
            Order::Servers(servers) => {
                self.known = Some(servers);
                if self.gathers {
                    self.gather();
                }
            }
            Order::Stream(number, bytes) => self.stream(number, Some(bytes)),
            Order::StreamOver(number) => self.stream(number, None),
            Order::Offer { restart, data, lines } => {
                let news = self.offer(restart, data, &lines);
                self.voice.say(news);
            }
            Order::Remote { is_offer, text } => {
                let news = match self.remote(is_offer, &text) {
                    Ok(()) => {
                        let mut media = sdp::told(&text);
                        // Only H.264 can leave our encoder. Use the same negotiated
                        // payloads as frame(), including profile compatibility.
                        for line in media.iter_mut().filter(|l| l.kind == "video" && l.receives) {
                            line.receives = self
                                .mids
                                .inner(&line.mid)
                                .and_then(|mid| self.rtc.media(Mid::from(mid)))
                                .is_some_and(|m| {
                                    self.rtc.codec_config().params().iter().any(|p| {
                                        p.spec().codec == Coded::H264
                                            && m.remote_pts().contains(&p.pt())
                                    })
                                });
                        }
                        News::Told(media)
                    }
                    Err(why) => News::Failed(why),
                };
                self.voice.say(news);
                self.connect_channels();
            }
            Order::Answer(lines) => {
                let news = if self.text.is_empty() { News::Failed("there is no offer".into()) } else { self.written(&lines, &[]) };
                self.voice.say(news);
            }
            Order::Gather => {
                self.gathers = true;
                if self.known.is_some() {
                    self.gather();
                }
            }
            Order::Candidate(text) => {
                if let Ok(way) = Candidate::from_sdp_string(&text) {
                    self.rtc.add_remote_candidate(way);
                    if !std::mem::replace(&mut self.tried, true) && !self.up {
                        self.voice.say(News::State(State::Checking));
                    }
                    self.settle(true);
                }
            }
            Order::Channel(channel) => self.add_channel(channel),
            Order::Data { channel, binary, last, bytes } => self.data(channel, binary, last, bytes),
            Order::Shut(number) => self.shut(number),
            Order::Frame(frame) => self.frame(frame),
            Order::WantKey(mid) => {
                let Some(mid) = self.mids.inner(&mid).map(Mid::from) else { return };
                if let Some(mut writer) = self.rtc.writer(mid) {
                    if writer.request_keyframe(None, KeyframeRequestKind::Pli).is_err() {
                        // It comes in several qualities.
                        for s in self.received.iter().filter(|s| s.mid == mid && s.rid.is_some()) {
                            let _ = writer.request_keyframe(s.rid, KeyframeRequestKind::Pli);
                        }
                    }
                }
                self.settle(true);
            }
            Order::Rate(rate) => {
                self.rtc.bwe().set_bitrate(Bitrate::kbps(50), Bitrate::bps(rate.into()));
                self.settle(true);
            }
            Order::Stats => {
                let text = self.stats();
                self.voice.say(News::Stats(text));
            }
            // The first is read before, the second is not for here, and the last ends the loop.
            Order::Open { .. } | Order::Named(_) | Order::Close => {}
        }
    }

    /// Forgets an offer that was never answered. `str0m` has kept parts of it, so if there was
    /// nothing before it, all begins again.
    fn drop_pending(&mut self) {
        if self.pending.take().is_none() || !self.fresh {
            return;
        }
        self.rtc = config().build(Instant::now());
        self.mids = Mids::default();
        self.offered = None;
        self.spent.clear();
        self.text.clear();
        self.settle(true);
        for (way, _) in self.ways.clone() {
            self.rtc.add_local_candidate(way);
            self.settle(true);
        }
    }

    fn offer(&mut self, restart: bool, data: bool, lines: &[Line]) -> News {
        // Script may ask twice and use the first one.
        if let Some((had, same, mids)) = self.wished.as_ref().filter(|_| self.pending.is_some() && !restart) {
            if (*had, same.as_slice()) == (data, lines) {
                let named: Vec<Line> = lines.iter().zip(mids).map(|(line, mid)| Line { mid: mid.clone(), ..line.clone() }).collect();
                return self.written(&named, &[]);
            }
        }
        self.drop_pending();
        let known: Vec<Option<Mid>> =
            lines.iter().map(|l| self.mids.inner(&l.mid).map(Mid::from).filter(|mid| !l.mid.is_empty() && self.rtc.media(*mid).is_some())).collect();
        // One is enough for the medium.
        let new = self.waiting.iter().filter(|_| data && !self.data).min_by_key(|c| c.stream.is_some()).cloned();
        if let Some(stream) = new.as_ref().and_then(|c| c.stream) {
            if self.spent.contains(&stream) {
                return News::Failed("the number of the channel was offered before".into());
            }
            self.spent.push(stream);
        }
        let mut api = self.rtc.sdp_api();
        let mut added = Vec::new();
        for (line, mid) in lines.iter().zip(known) {
            if let Some(mid) = mid {
                api.set_direction(mid, direction(line));
                continue;
            }
            let kind = if line.kind == Kind::Video { MediaKind::Video } else { MediaKind::Audio };
            let layers = (line.kind == Kind::Video && line.layers.len() > 1).then(|| {
                let mut all = Simulcast::new();
                line.layers.iter().for_each(|name| all.add_send_layer(SimulcastLayer::new(name)));
                all
            });
            let track = Some(line.track.clone()).filter(|t| !t.is_empty());
            added.push(api.add_media(kind, direction(line), Some(line.stream.clone()), track, layers));
        }
        self.offered = new.map(|c| (c.number, api.add_channel_with_config(settings(&c))));
        if restart {
            api.ice_restart(true);
        }
        let made = api.apply();
        self.settle(true);
        match made {
            Some((offer, pending)) => {
                self.text = offer.to_sdp_string();
                self.pending = Some(Pending::Offer(pending));
            }
            None if !self.text.is_empty() => {
                let open = |l: &str| if l.starts_with("a=setup:") { "a=setup:actpass".to_owned() } else { l.to_owned() };
                self.text = self.text.lines().map(|l| open(l) + "\r\n").collect();
                self.pending = Some(Pending::Same);
            }
            None => return News::Failed("there is nothing to be offered".into()),
        }
        let news = self.written(lines, &added);
        if let News::Text(_, mids) = &news {
            self.wished = Some((data, lines.to_vec(), mids.clone()));
        }
        news
    }

    /// The last text of this side as script shall see it. `added` are the new ones of the lines.
    fn written(&mut self, lines: &[Line], added: &[Mid]) -> News {
        let text = self.mids.write(&self.text);
        let mut added = added.iter();
        let mids: Vec<String> = lines
            .iter()
            .map(|line| {
                if !line.mid.is_empty() {
                    return line.mid.clone();
                }
                added.next().and_then(|mid| self.mids.outer(mid)).unwrap_or_default().to_owned()
            })
            .collect();
        let wanted: Vec<(String, &Line)> = mids.iter().cloned().zip(lines).filter(|w| !w.0.is_empty()).collect();
        let Some(text) = sdp::as_wanted(&text, &wanted) else {
            return News::Failed("no common video codec".into());
        };
        if self.pending.is_none() {
            for medium in sdp::told(&text).into_iter().filter(|m| m.kind == "video") {
                let Some(mid) = self.mids.inner(&medium.mid).map(Mid::from) else {
                    continue;
                };
                if medium.is_off {
                    self.rtc.sdp_api().stop_media(mid);
                } else {
                    self.rtc
                        .sdp_api()
                        .set_direction(mid, negotiated_direction(medium.sends, medium.receives));
                }
            }
        }
        let (text, _) = sdp::without_candidates(&text);
        News::Text(text, mids)
    }

    fn remote(&mut self, is_offer: bool, text: &str) -> Result<(), String> {
        if is_offer {
            self.drop_pending();
        }
        // Names of an offer that is refused are not kept.
        let mut mids = self.mids.clone();
        let inner = mids.read(text).ok_or("too many media")?;
        let has_data = sdp::told(text).iter().any(|t| t.kind == "application" && !t.is_off);
        if is_offer {
            let offer = SdpOffer::from_sdp_string(&inner).map_err(|e| e.to_string())?;
            let answer = self.rtc.sdp_api().accept_offer(offer);
            let answer = answer.map(|a| a.to_sdp_string()).map_err(|e| e.to_string());
            self.settle(true);
            self.text = sdp::offer_order(&inner, &answer?);
        } else {
            let answer = SdpAnswer::from_sdp_string(&inner).map_err(|e| e.to_string())?;
            match self.pending.take() {
                Some(Pending::Offer(pending)) => {
                    let done = self.rtc.sdp_api().accept_answer(pending, answer).map_err(|e| e.to_string());
                    self.settle(true);
                    done?;
                }
                Some(Pending::Same) => {}
                None => return Err("there is no offer that this could answer".into()),
            }
            if has_data {
                if let Some((number, id)) = self.offered.take() {
                    self.waiting.retain(|c| c.number != number);
                    self.channels.push((number, id));
                }
            }
        }
        (self.mids, self.fresh) = (mids, false);
        self.data |= has_data;
        Ok(())
    }

    // ----- ways to this side -----

    fn gather(&mut self) {
        if self.sockets.is_empty() {
            let own = [own_address("0.0.0.0:0", "192.0.2.1:9"), own_address("[::]:0", "[2001:db8::1]:9")];
            let mut own: Vec<IpAddr> = own.into_iter().flatten().collect();
            if own.is_empty() {
                // No network: pages of this machine can still speak to each other.
                own.push(IpAddr::from([127, 0, 0, 1]));
            }
            for ip in own {
                let Ok(udp) = UdpSocket::bind((ip, 0)) else { continue };
                let Ok(at) = udp.local_addr() else { continue };
                if udp.set_nonblocking(true).is_ok() {
                    self.sockets.push(Socket { udp, at });
                }
            }
            let hosts: Vec<SocketAddr> = self.sockets.iter().map(|s| s.at).collect();
            for at in hosts.iter().filter(|_| !self.relayed).copied().collect::<Vec<_>>() {
                let Ok(way) = Candidate::host(at, Protocol::Udp) else { continue };
                let name = if self.shown { None } else { made_up() };
                if name.is_none() && !self.shown {
                    continue;
                }
                if let Some(name) = &name {
                    self.voice.say(News::Name(name.clone(), at));
                }
                self.add_way(way, name.as_deref());
            }
            let now = Instant::now();
            for server in self.known.clone().unwrap_or_default() {
                for (at, host) in hosts.iter().enumerate() {
                    let fits = match server.at {
                        Reach::Udp(to) => host.is_ipv4() == to.is_ipv4() && !(self.relayed && server.login.is_none()),
                        // Once, whatever this machine has.
                        Reach::Stream(_) => at == 0,
                    };
                    if fits {
                        self.servers.push((at, Turn::at(server.at, server.login.clone(), now)));
                        self.tell(self.servers.len() - 1);
                    }
                }
            }
        } else {
            // After a restart they are the same.
            for (_, text) in &self.ways {
                self.voice.say(News::Candidate(text.clone()));
            }
            self.gathered = false;
        }
        self.look_gathered();
    }

    fn add_way(&mut self, way: Candidate, name: Option<&str>) {
        let text = way.to_sdp_string();
        // `str0m` refuses one that it has already.
        if self.over || self.rtc.add_local_candidate(way.clone()).is_none() {
            return;
        }
        let text = sdp::hidden(text.strip_prefix("a=").unwrap_or(&text), name);
        self.voice.say(News::Candidate(text.clone()));
        self.ways.push((way, text));
        self.settle(true);
    }

    fn look_gathered(&mut self) {
        if self.gathers && !self.gathered && !self.servers.iter().any(|s| s.1.is_waiting()) {
            self.gathered = true;
            self.voice.say(News::Gathered);
        }
    }

    // ----- data -----

    fn add_channel(&mut self, channel: Channel) {
        let is_known = |n: u32| self.waiting.iter().any(|c| c.number == n) || self.channels.iter().any(|c| c.0 == n);
        // The same number twice would end the process.
        let is_taken = channel.stream.is_some_and(|s| self.agreed.contains(&s));
        if is_known(channel.number) || is_taken || self.waiting.len() + self.channels.len() >= MAX_CHANNELS {
            self.voice.say(News::Shut(channel.number));
            return;
        }
        self.agreed.extend(channel.stream);
        self.waiting.push(channel);
        self.connect_channels();
    }

    /// Opens those that have waited for the first agreement.
    fn connect_channels(&mut self) {
        if !self.data || self.over {
            return;
        }
        for channel in std::mem::take(&mut self.waiting) {
            if channel.stream.is_some_and(|s| self.spent.contains(&s)) {
                self.voice.say(News::Shut(channel.number));
                continue;
            }
            let id = self.rtc.direct_api().create_data_channel(settings(&channel));
            self.channels.push((channel.number, id));
            self.settle(true);
        }
    }

    fn shut(&mut self, number: u32) {
        let had = self.waiting.len();
        self.waiting.retain(|c| c.number != number);
        self.parts.retain(|p| p.0 != number);
        if self.waiting.len() != had {
            self.voice.say(News::Shut(number));
        } else if let Some(id) = self.channels.iter().find(|c| c.0 == number).map(|c| c.1) {
            // What was sent before still goes out.
            self.pump();
            self.rtc.direct_api().close_data_channel(id);
            self.settle(true);
        }
    }

    fn data(&mut self, channel: u32, binary: bool, last: bool, bytes: Vec<u8>) {
        let at = match self.parts.iter().position(|p| p.0 == channel) {
            Some(at) => at,
            None if self.channels.iter().any(|c| c.0 == channel) => {
                self.parts.push((channel, Vec::new()));
                self.parts.len() - 1
            }
            None => return,
        };
        let Some((_, whole)) = self.parts.get_mut(at) else { return };
        let Some(queued) = reserve_part(self.queued, bytes.len(), last) else { return self.settle(false) };
        if whole.len().saturating_add(bytes.len()) > MAX_MESSAGE {
            return self.settle(false);
        }
        whole.extend_from_slice(&bytes);
        self.queued = queued;
        if last {
            let (_, whole) = self.parts.swap_remove(at);
            self.queue.push_back((channel, binary, whole));
            self.pump();
        }
    }

    /// Sends messages as long as there is room.
    fn pump(&mut self) {
        while let Some((number, binary, bytes)) = self.queue.front().filter(|_| !self.over) {
            let id = self.channels.iter().find(|c| c.0 == *number).map(|c| c.1);
            let open = match id {
                Some(id) => self.rtc.channel(id),
                None => None,
            };
            let sent = match open {
                // Closed meanwhile.
                None => Ok(true),
                Some(mut channel) => channel.write(*binary, bytes),
            };
            if matches!(sent, Ok(false)) {
                return;
            }
            let (number, length) = (*number, bytes.len());
            self.queue.pop_front();
            self.queued = self.queued.saturating_sub(length + MESSAGE_COST);
            self.voice.say(News::Left(number, length as u32));
            self.settle(true);
        }
    }

    // ----- media -----

    fn frame(&mut self, frame: Frame) {
        let Some(mid) = self.mids.inner(&frame.mid).map(Mid::from).filter(|_| self.up) else { return };
        let Some(mut writer) = self.rtc.writer(mid) else { return };
        let (codec, clock) = coded(frame.codec);
        // For H.264 pictures that are cut into several packets.
        let chosen = writer.payload_params().filter(|p| p.spec().codec == codec).min_by_key(|p| p.spec().format.packetization_mode != Some(1)).map(|p| p.pt());
        let Some(pt) = chosen else { return };
        if !frame.layer.is_empty() {
            writer = writer.rid(Rid::from(frame.layer.as_str()));
        }
        // What cannot be sent is lost; the next picture that needs no other one mends it.
        let _ = writer.write(pt, Instant::now(), MediaTime::new(frame.time, clock), frame.bytes);
        self.settle(true);
    }

    /// No address is in it: those of the other side may stand for names that script knows them by.
    fn stats(&self) -> String {
        let mut out = String::from("{");
        if let Some(s) = &self.last {
            let _ = write!(out, "\"bytesReceived\":{},\"bytesSent\":{},", s.peer_bytes_rx, s.peer_bytes_tx);
            if let Some(rtt) = s.rtt {
                let _ = write!(out, "\"currentRoundTripTime\":{:.4},", rtt.as_secs_f64());
            }
            if let Some(rate) = s.bwe_tx {
                let _ = write!(out, "\"availableOutgoingBitrate\":{},", rate.as_u64());
            }
        }
        let name = |mid: &Mid, rid: Option<Rid>| {
            let mid = self.mids.outer(mid).unwrap_or("");
            let mid: String = mid.chars().filter(|c| c.is_ascii_graphic() && !matches!(c, '"' | '\\')).collect();
            format!("\"mid\":\"{mid}\",\"rid\":\"{}\"", rid.map(|r| r.to_string()).unwrap_or_default())
        };
        let sent: Vec<String> = self
            .sent
            .iter()
            .map(|s| {
                let rest = format!("\"bytesSent\":{},\"packetsSent\":{},\"nackCount\":{},\"pliCount\":{},\"firCount\":{}", s.bytes, s.packets, s.nacks, s.plis, s.firs);
                format!("{{{},{rest}}}", name(&s.mid, s.rid))
            })
            .collect();
        let received: Vec<String> = self
            .received
            .iter()
            .map(|s| {
                let rest = format!("\"bytesReceived\":{},\"packetsReceived\":{},\"nackCount\":{},\"pliCount\":{},\"firCount\":{}", s.bytes, s.packets, s.nacks, s.plis, s.firs);
                format!("{{{},{rest}}}", name(&s.mid, s.rid))
            })
            .collect();
        let _ = write!(out, "\"sent\":[{}],\"received\":[{}]}}", sent.join(","), received.join(","));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn even_an_empty_message_needs_room_in_the_send_queue() {
        let almost_full = MAX_WAITING - MESSAGE_COST;
        assert_eq!(reserve_part(almost_full, 0, true), Some(MAX_WAITING));
        assert_eq!(reserve_part(MAX_WAITING, 0, true), None);
        let partial = reserve_part(almost_full - 1, 1, false).unwrap();
        assert_eq!(reserve_part(partial, 0, true), Some(MAX_WAITING));
        assert_eq!(reserve_part(partial, 1, true), None);
    }
}
