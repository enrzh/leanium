//! What script, the browser and `leanium-call` say to each other about a connection.
//!
//! An [`Order`] goes towards the network, [`News`] towards script. Both are made from a
//! [`Word`], and only if every part of it is there and within its limits.

use std::net::SocketAddr;

use lean_ipc::call::{Word, MAX_BYTES, MAX_TEXT};

/// Most media of a connection.
pub const MAX_LINES: usize = 100;
/// Most servers that a page may name.
pub const MAX_SERVERS: usize = 16;
/// Longest name, label and the like.
pub const MAX_NAME: usize = 1024;
/// Longest part of a message of a data channel.
pub const MAX_PART: usize = 64 << 10;
/// Longest message of a data channel, both ways; what the other side is told, too.
pub const MAX_MESSAGE: usize = 256 << 10;
/// Most qualities of a picture that are sent at once.
pub const MAX_LAYERS: usize = 3;

/// Sound or picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Sound.
    Audio,
    /// Pictures.
    Video,
}

/// How something is coded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    /// Sound.
    Opus,
    /// Pictures that every other end can send.
    Vp8,
    /// Pictures that the hardware codes.
    H264,
    /// Pictures.
    Vp9,
}

const CODECS: [Codec; 4] = [Codec::Opus, Codec::Vp8, Codec::H264, Codec::Vp9];

/// How a server is reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    /// By UDP, at this address.
    Udp(SocketAddr),
    /// By a connection of the browser with this number, see [`Order::Stream`].
    Stream(u32),
}

/// A server that says how this machine looks from outside, or passes packets on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Server {
    /// Where it is.
    pub at: Reach,
    /// With name and password it is one that passes on (TURN).
    pub login: Option<(String, String)>,
}

/// One medium as this side wants it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    /// Its name in the session; empty for a new one.
    pub mid: String,
    /// What it is.
    pub kind: Kind,
    /// Whether this side sends.
    pub sends: bool,
    /// Whether this side receives.
    pub receives: bool,
    /// The stream and the track that the other side is told.
    pub stream: String,
    /// See `stream`.
    pub track: String,
    /// The names of the qualities that are sent at once, if there are several.
    pub layers: Vec<String>,
    /// Preferred video formats, in order. Empty keeps the transport defaults.
    pub codecs: Vec<Codec>,
}

/// One medium as the other side has described it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Told {
    /// Its name in the session.
    pub mid: String,
    /// `audio`, `video` or `application`.
    pub kind: String,
    /// Whether the other side sends.
    pub sends: bool,
    /// Whether the other side receives.
    pub receives: bool,
    /// It was refused or stopped.
    pub is_off: bool,
    /// Its streams, with a space between them.
    pub streams: String,
    /// Its track.
    pub track: String,
}

/// A data channel.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Channel {
    /// What both ends of the socket call it: even ones are given by script, odd ones there.
    pub number: u32,
    /// For people.
    pub label: String,
    /// For the page.
    pub protocol: String,
    /// Messages arrive in order.
    pub ordered: bool,
    /// How often a message is sent again at most.
    pub again: Option<u16>,
    /// For how many milliseconds.
    pub lifetime: Option<u16>,
    /// The number that both pages have agreed on, or that the protocol has given.
    pub stream: Option<u16>,
}

/// Towards the network.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Order {
    /// Begins a connection.
    Open {
        /// Only by way of servers that pass on.
        relayed: bool,
        /// Script may see addresses of this machine.
        shown: bool,
    },
    /// The servers, once their names are known. The names themselves are in [`Order::Named`].
    Servers(Vec<Server>),
    /// Servers as script names them: address, user, password. Only for the browser.
    Named(Vec<[String; 3]>),
    /// Make an offer. Answered by [`News::Text`] or [`News::Failed`].
    Offer {
        /// Look for new ways.
        restart: bool,
        /// There is a data channel.
        data: bool,
        /// All media, those of the session first.
        lines: Vec<Line>,
    },
    /// What the other side has said. Answered by [`News::Told`] or [`News::Failed`].
    Remote {
        /// Or an answer.
        is_offer: bool,
        /// The description.
        text: String,
    },
    /// Make the answer to the offer that was taken last. Answered as [`Order::Offer`].
    Answer(Vec<Line>),
    /// The page has used the last text: look for ways to the other side.
    Gather,
    /// A way that the other side has.
    Candidate(String),
    /// A new data channel.
    Channel(Channel),
    /// A part of a message.
    Data {
        /// Of which channel.
        channel: u32,
        /// Not text.
        binary: bool,
        /// It ends here.
        last: bool,
        /// The part.
        bytes: Vec<u8>,
    },
    /// Close a channel.
    Shut(u32),
    /// A coded picture or 20 ms of sound.
    Frame(Frame),
    /// The next picture of this medium shall need no other one.
    WantKey(String),
    /// How many bits a second would be of use for pictures.
    Rate(u32),
    /// Say how it goes. Answered by [`News::Stats`].
    Stats,
    /// Bytes from a server that is reached by a stream.
    Stream(u32, Vec<u8>),
    /// That is over, or never was.
    StreamOver(u32),
    /// The end.
    Close,
}

/// A coded picture or a packet of sound.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    /// Of which medium.
    pub mid: String,
    /// Which quality, if there are several.
    pub layer: String,
    /// How it is coded.
    pub codec: Codec,
    /// In units of the codec: 48,000 or 90,000 a second.
    pub time: u64,
    /// Nothing is missing before it.
    pub follows: bool,
    /// The bytes; H.264 with start codes.
    pub bytes: Vec<u8>,
}

/// How far a connection is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Ways are tried.
    Checking,
    /// One works, and all is encrypted.
    Connected,
    /// Nothing has come for a while.
    Disconnected,
    /// It will not work any more.
    Failed,
    /// The other side has ended it.
    Closed,
}

const STATES: [State; 5] = [State::Checking, State::Connected, State::Disconnected, State::Failed, State::Closed];

/// Towards script.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum News {
    /// An offer or answer of this side, with the names of its media in the order of the lines.
    Text(String, Vec<String>),
    /// What the other side has described.
    Told(Vec<Told>),
    /// The last question cannot be answered.
    Failed(String),
    /// A way to this side.
    Candidate(String),
    /// There are no more.
    Gathered,
    /// See there.
    State(State),
    /// A channel is open, one of the other side if its number is odd.
    Channel(Channel),
    /// A part of a message.
    Data {
        /// Of which channel.
        channel: u32,
        /// Not text.
        binary: bool,
        /// It ends here.
        last: bool,
        /// The part.
        bytes: Vec<u8>,
    },
    /// So many bytes of what script has sent on this channel wait no longer.
    Left(u32, u32),
    /// A channel is closed.
    Shut(u32),
    /// A coded picture or a packet of sound has come. Not for script.
    Frame(Frame),
    /// The other side needs a picture that needs no other one, of this medium and quality. Not for script.
    WantKey(String, String),
    /// So many bits a second get through. Not for script.
    Rate(u32),
    /// How it goes, as an object of JSON.
    Stats(String),
    /// A made-up name for an address of this machine. Only for the browser.
    Name(String, SocketAddr),
    /// The process is gone. Only from the browser.
    Lost,
    /// A packet for a server that is reached by a stream. Only for the browser.
    Stream(u32, Vec<u8>),
}

/// Takes a word apart, in order.
struct Parts {
    numbers: std::vec::IntoIter<u64>,
    texts: std::vec::IntoIter<String>,
    bytes: Vec<u8>,
}

impl Parts {
    fn flag(&mut self) -> Option<bool> {
        match self.numbers.next()? {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }

    fn small(&mut self) -> Option<u32> {
        self.numbers.next()?.try_into().ok()
    }

    /// 0 for none, else one more than it is.
    fn short(&mut self) -> Option<Option<u16>> {
        match self.numbers.next()? {
            0 => Some(None),
            n => u16::try_from(n - 1).ok().map(Some),
        }
    }

    fn count(&mut self, most: usize) -> Option<usize> {
        self.numbers.next()?.try_into().ok().filter(|n| *n <= most)
    }

    fn name(&mut self) -> Option<String> {
        self.texts.next().filter(|t| t.len() <= MAX_NAME)
    }

    /// One that stands in a line of a description, between spaces.
    fn token(&mut self) -> Option<String> {
        self.name().filter(|t| t.len() <= 256 && t.bytes().all(|b| b.is_ascii_graphic()))
    }

    /// The same with spaces.
    fn tokens(&mut self) -> Option<String> {
        self.name().filter(|t| t.bytes().all(|b| b.is_ascii_graphic() || b == b' '))
    }

    fn line(&mut self) -> Option<Line> {
        let kind = if self.flag()? { Kind::Video } else { Kind::Audio };
        let (sends, receives, layers) = (self.flag()?, self.flag()?, self.count(MAX_LAYERS)?);
        let (mid, stream, track) = (self.token()?, self.token()?, self.token()?);
        let mut names: Vec<String> = Vec::new();
        for _ in 0..layers {
            let name = self.token().filter(|t| (1..=8).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_alphanumeric()))?;
            if names.contains(&name) {
                return None;
            }
            names.push(name);
        }
        let codecs = match kind {
            Kind::Audio => Vec::new(),
            Kind::Video => self.list(2, |p| match p.numbers.next()? {
                1 => Some(Codec::Vp8),
                2 => Some(Codec::H264),
                _ => None,
            })?,
        };
        Some(Line { mid, kind, sends, receives, stream, track, layers: names, codecs })
    }

    fn told(&mut self) -> Option<Told> {
        let (sends, receives, is_off) = (self.flag()?, self.flag()?, self.flag()?);
        Some(Told { mid: self.token()?, kind: self.token()?, sends, receives, is_off, streams: self.tokens()?, track: self.token()? })
    }

    fn list<T>(&mut self, most: usize, mut one: impl FnMut(&mut Parts) -> Option<T>) -> Option<Vec<T>> {
        (0..self.count(most)?).map(|_| one(self)).collect()
    }

    fn channel(&mut self) -> Option<Channel> {
        let (number, ordered) = (self.small()?, self.flag()?);
        let (again, lifetime, stream) = (self.short()?, self.short()?, self.short()?);
        // Not both, and 65535 is no number of a stream.
        if again.is_some() && lifetime.is_some() || stream == Some(u16::MAX) {
            return None;
        }
        Some(Channel { number, label: self.long()?, protocol: self.long()?, ordered, again, lifetime, stream })
    }

    /// Labels may have any 65535 bytes.
    fn long(&mut self) -> Option<String> {
        self.texts.next().filter(|t| t.len() <= usize::from(u16::MAX))
    }

    fn part(&mut self) -> Option<(u32, bool, bool, Vec<u8>)> {
        let (channel, binary, last) = (self.small()?, self.flag()?, self.flag()?);
        let bytes = std::mem::take(&mut self.bytes);
        // One without bytes that is not the last could go on without end.
        ((last || !bytes.is_empty()) && bytes.len() <= MAX_PART).then_some((channel, binary, last, bytes))
    }

    fn stream(&mut self) -> Option<Vec<u8>> {
        Some(std::mem::take(&mut self.bytes)).filter(|b| !b.is_empty() && b.len() <= MAX_PART)
    }

    fn frame(&mut self) -> Option<Frame> {
        let codec = *CODECS.get(self.small()? as usize)?;
        let (time, follows) = (self.numbers.next()?, self.flag()?);
        let (mid, layer, bytes) = (self.token()?, self.token()?, std::mem::take(&mut self.bytes));
        (!bytes.is_empty() && bytes.len() <= MAX_BYTES).then_some(Frame { mid, layer, codec, time, follows, bytes })
    }

    fn address(&mut self) -> Option<SocketAddr> {
        self.texts.next()?.parse().ok()
    }
}

fn parts(word: Word) -> Option<(u8, Parts)> {
    word.fits().then(|| (word.what, Parts { numbers: word.numbers.into_iter(), texts: word.texts.into_iter(), bytes: word.bytes }))
}

/// Puts a word together, in the same order.
struct Make(Word);

impl Make {
    fn of(what: u8) -> Make {
        Make(Word { what, ..Word::default() })
    }

    fn n(mut self, n: impl Into<u64>) -> Make {
        self.0.numbers.push(n.into());
        self
    }

    fn short(self, n: Option<u16>) -> Make {
        self.n(n.map_or(0, |n| u64::from(n) + 1))
    }

    fn t(mut self, text: impl Into<String>) -> Make {
        self.0.texts.push(text.into());
        self
    }

    fn b(mut self, bytes: Vec<u8>) -> Make {
        self.0.bytes = bytes;
        self
    }

    fn list<T>(self, all: Vec<T>, one: impl Fn(Make, T) -> Make) -> Make {
        let start = self.n(all.len() as u64);
        all.into_iter().fold(start, one)
    }

    fn lines(self, lines: Vec<Line>) -> Make {
        self.list(lines, |m, l| {
            let m = m.n(l.kind == Kind::Video).n(l.sends).n(l.receives).n(l.layers.len() as u64).t(l.mid).t(l.stream).t(l.track);
            let m = if l.kind == Kind::Video { m.list(l.codecs, |m, c| m.n(c as u64)) } else { m };
            l.layers.into_iter().fold(m, Make::t)
        })
    }

    fn channel(self, c: Channel) -> Make {
        self.n(c.number).n(c.ordered).short(c.again).short(c.lifetime).short(c.stream).t(c.label).t(c.protocol)
    }

    fn frame(self, f: Frame) -> Make {
        let codec = CODECS.iter().position(|c| *c == f.codec).unwrap_or(0) as u64;
        self.n(codec).n(f.time).n(f.follows).t(f.mid).t(f.layer).b(f.bytes)
    }
}

impl Order {
    /// Reads one; `None` if it is nothing that may be said.
    pub fn of(word: Word) -> Option<Order> {
        let (what, mut p) = parts(word)?;
        let order = match what {
            1 => Order::Open { relayed: p.flag()?, shown: p.flag()? },
            2 => Order::Servers(p.list(MAX_SERVERS, |p| {
                let has_login = p.flag()?;
                let at = if p.flag()? { Reach::Stream(p.small()?) } else { Reach::Udp(p.address()?) };
                Some(Server { at, login: if has_login { Some((p.name()?, p.name()?)) } else { None } })
            })?),
            3 => Order::Named(p.list(MAX_SERVERS, |p| Some([p.name()?, p.name()?, p.name()?]))?),
            4 => Order::Offer { restart: p.flag()?, data: p.flag()?, lines: p.list(MAX_LINES, Parts::line)? },
            5 => Order::Remote { is_offer: p.flag()?, text: p.texts.next().filter(|t| t.len() <= MAX_TEXT)? },
            6 => Order::Answer(p.list(MAX_LINES, Parts::line)?),
            7 => Order::Gather,
            8 => Order::Candidate(p.tokens()?),
            // Even ones are script's.
            9 => Order::Channel(p.channel().filter(|c| c.number % 2 == 0)?),
            10 => {
                let (channel, binary, last, bytes) = p.part()?;
                Order::Data { channel, binary, last, bytes }
            }
            11 => Order::Shut(p.small()?),
            12 => Order::Frame(p.frame()?),
            13 => Order::WantKey(p.token()?),
            14 => Order::Rate(p.small()?),
            15 => Order::Stats,
            16 => Order::Close,
            17 => Order::Stream(p.small()?, p.stream()?),
            18 => Order::StreamOver(p.small()?),
            _ => return None,
        };
        Some(order)
    }

    /// The word for it.
    pub fn word(self) -> Word {
        match self {
            Order::Open { relayed, shown } => Make::of(1).n(relayed).n(shown),
            Order::Servers(all) => Make::of(2).list(all, |m, s| {
                let m = m.n(s.login.is_some());
                let m = match s.at {
                    Reach::Udp(at) => m.n(false).t(at.to_string()),
                    Reach::Stream(number) => m.n(true).n(number),
                };
                match s.login {
                    Some((user, password)) => m.t(user).t(password),
                    None => m,
                }
            }),
            Order::Named(all) => Make::of(3).list(all, |m, texts| texts.into_iter().fold(m, Make::t)),
            Order::Offer { restart, data, lines } => Make::of(4).n(restart).n(data).lines(lines),
            Order::Remote { is_offer, text } => Make::of(5).n(is_offer).t(text),
            Order::Answer(lines) => Make::of(6).lines(lines),
            Order::Gather => Make::of(7),
            Order::Candidate(text) => Make::of(8).t(text),
            Order::Channel(channel) => Make::of(9).channel(channel),
            Order::Data { channel, binary, last, bytes } => Make::of(10).n(channel).n(binary).n(last).b(bytes),
            Order::Shut(channel) => Make::of(11).n(channel),
            Order::Frame(frame) => Make::of(12).frame(frame),
            Order::WantKey(mid) => Make::of(13).t(mid),
            Order::Rate(rate) => Make::of(14).n(rate),
            Order::Stats => Make::of(15),
            Order::Close => Make::of(16),
            Order::Stream(number, bytes) => Make::of(17).n(number).b(bytes),
            Order::StreamOver(number) => Make::of(18).n(number),
        }
        .0
    }

    /// Whether script may say this itself. The rest is made by the browser.
    pub fn is_for_script(&self) -> bool {
        !matches!(self, Order::Servers(_) | Order::Frame(_) | Order::WantKey(_) | Order::Rate(_) | Order::Stream(..) | Order::StreamOver(_))
    }
}

impl News {
    /// Reads one; `None` if it is nothing that may be said.
    pub fn of(word: Word) -> Option<News> {
        let (what, mut p) = parts(word)?;
        let news = match what {
            1 => News::Text(p.texts.next()?, p.list(MAX_LINES, Parts::token)?),
            2 => News::Told(p.list(MAX_LINES + 1, Parts::told)?),
            3 => News::Failed(p.name()?),
            4 => News::Candidate(p.tokens()?),
            5 => News::Gathered,
            6 => News::State(*STATES.get(p.small()? as usize)?),
            7 => News::Channel(p.channel()?),
            8 => {
                let (channel, binary, last, bytes) = p.part()?;
                News::Data { channel, binary, last, bytes }
            }
            9 => News::Left(p.small()?, p.small()?),
            10 => News::Shut(p.small()?),
            11 => News::Frame(p.frame()?),
            12 => News::WantKey(p.token()?, p.token()?),
            13 => News::Rate(p.small()?),
            14 => News::Stats(p.texts.next()?),
            15 => News::Name(p.token()?, p.address()?),
            16 => News::Lost,
            17 => News::Stream(p.small()?, p.stream()?),
            _ => return None,
        };
        Some(news)
    }

    /// The word for it.
    pub fn word(self) -> Word {
        match self {
            News::Text(text, mids) => Make::of(1).t(text).list(mids, Make::t),
            News::Told(all) => Make::of(2).list(all, |m, l| m.n(l.sends).n(l.receives).n(l.is_off).t(l.mid).t(l.kind).t(l.streams).t(l.track)),
            News::Failed(mut why) => {
                why.truncate(why.floor_char_boundary(MAX_NAME));
                Make::of(3).t(why)
            }
            News::Candidate(text) => Make::of(4).t(text),
            News::Gathered => Make::of(5),
            News::State(state) => Make::of(6).n(STATES.iter().position(|s| *s == state).unwrap_or(0) as u64),
            News::Channel(channel) => Make::of(7).channel(channel),
            News::Data { channel, binary, last, bytes } => Make::of(8).n(channel).n(binary).n(last).b(bytes),
            News::Left(channel, bytes) => Make::of(9).n(channel).n(bytes),
            News::Shut(channel) => Make::of(10).n(channel),
            News::Frame(frame) => Make::of(11).frame(frame),
            News::WantKey(mid, layer) => Make::of(12).t(mid).t(layer),
            News::Rate(rate) => Make::of(13).n(rate),
            News::Stats(text) => Make::of(14).t(text),
            News::Name(name, at) => Make::of(15).t(name).t(at.to_string()),
            News::Lost => Make::of(16),
            News::Stream(number, bytes) => Make::of(17).n(number).b(bytes),
        }
        .0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line() -> Line {
        Line { codecs: vec![Codec::Vp8, Codec::H264], mid: "0".into(), kind: Kind::Video, sends: true, receives: false, stream: "s".into(), track: "t".into(), layers: vec!["h".into(), "l".into()] }
    }

    #[test]
    fn full_video_offer_fits() {
        let offer = Order::Offer { restart: false, data: true, lines: vec![line(); MAX_LINES] };
        let word = offer.clone().word();
        assert!(word.fits());
        assert_eq!(Order::of(word), Some(offer));
    }

    #[test]
    fn words_come_back_as_they_were() {
        let at: SocketAddr = "192.0.2.1:3478".parse().unwrap();
        let channel = Channel { number: 2, label: "ä".into(), ordered: true, again: Some(0), stream: Some(5), ..Channel::default() };
        let frame = Frame { mid: "1".into(), layer: String::new(), codec: Codec::H264, time: 90, follows: true, bytes: vec![1] };
        let orders = [
            Order::Open { relayed: true, shown: false },
            Order::Servers(vec![Server { at: Reach::Stream(7), login: Some(("u".into(), "p".into())) }, Server { at: Reach::Udp(at), login: None }]),
            Order::Stream(7, vec![1, 2]),
            Order::StreamOver(7),
            Order::Named(vec![["stun:a".into(), String::new(), String::new()]]),
            Order::Offer { restart: false, data: true, lines: vec![line(), Line { layers: vec![], ..line() }] },
            Order::Remote { is_offer: true, text: "v=0\r\n".into() },
            Order::Answer(vec![line()]),
            Order::Candidate("candidate:1 1 udp 1 a.local 1 typ host".into()),
            Order::Channel(channel.clone()),
            Order::Data { channel: 2, binary: true, last: true, bytes: vec![] },
            Order::Frame(frame.clone()),
            Order::Rate(1),
        ];
        for order in orders {
            assert_eq!(Order::of(order.clone().word()), Some(order));
        }
        let news = [
            News::Text("v=0".into(), vec!["0".into()]),
            News::Told(vec![Told { mid: "0".into(), kind: "audio".into(), sends: true, streams: "a b".into(), ..Told::default() }]),
            News::State(State::Failed),
            News::Channel(channel),
            News::Frame(frame),
            News::Name("x.local".into(), at),
            News::Left(2, 10),
            News::Stream(3, vec![1]),
        ];
        for one in news {
            assert_eq!(News::of(one.clone().word()), Some(one));
        }
    }

    #[test]
    fn what_does_not_fit_is_no_word() {
        let bad = |what: u8, numbers: &[u64], texts: &[&str], bytes: usize| {
            Order::of(Word { what, numbers: numbers.to_vec(), texts: texts.iter().map(|t| (*t).to_owned()).collect(), bytes: vec![0; bytes] })
        };
        assert_eq!(bad(0, &[], &[], 0), None);
        assert_eq!(bad(1, &[2, 0], &[], 0), None);
        assert_eq!(bad(2, &[u64::MAX], &[], 0), None);
        // An odd channel, one with two limits, and a part that is too long or empty.
        assert_eq!(bad(9, &[1, 1, 0, 0, 0], &["", ""], 0), None);
        assert_eq!(bad(9, &[2, 1, 1, 1, 0], &["", ""], 0), None);
        assert_eq!(bad(10, &[2, 1, 1], &[], MAX_PART + 1), None);
        assert_eq!(bad(10, &[2, 1, 0], &[], 0), None);
        // A line break would begin a line of its own in the description.
        assert_eq!(bad(6, &[1, 0, 1, 1, 0], &["", "a\r\nb", "t"], 0), None);
        assert_eq!(bad(8, &[], &["a\nb"], 0), None);
        assert_eq!(bad(12, &[9, 0, 0], &["0", ""], 1), None);
    }
}
