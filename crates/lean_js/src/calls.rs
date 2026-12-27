//! `RTCPeerConnection`: the way between `prelude_calls.js` and the host, which has the network of
//! connections in a process of its own. What is said are words with numbers, texts and bytes, whose
//! meaning is in `lean_call::words`; the host checks each of them. Only messages of data channels are
//! looked at here: they go and come in parts, and script gets them whole.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use crate::bindings::{add_native, Args, Natives, Ret, Scope};
use crate::capture::{self, TrackEar};
use crate::ffi;
use crate::messages::{self, Event, Mail};
use crate::state::Shared;
use crate::strings::{js_str, to_text};
use crate::web::byte_array;

/// Connections of a document.
const MAX_CALLS: usize = 64;
/// What a connection may bring before script has looked at it. After that it is lost.
const MAX_WAITING: usize = 64 << 20;
/// What a word counts for beside its bytes.
const OVERHEAD: usize = 200;
/// Longest part of a message, and longest message, as in `lean_call::words`.
const PART: usize = 64 << 10;
const MAX_MESSAGE: usize = 256 << 10;
/// Numbers and texts of a word.
const MAX_ITEMS: u32 = 1024;

/// The words that are looked at here: parts of messages in both directions, and the end.
const SEND: u8 = 10;
const RECEIVED: u8 = 8;
const LOST: u8 = 16;

/// Something about a connection, in either direction. See `lean_call::words`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CallWord {
    /// What it is.
    pub what: u8,
    /// Its numbers.
    pub numbers: Vec<u64>,
    /// Its texts.
    pub texts: Vec<String>,
    /// Its bytes.
    pub bytes: Vec<u8>,
}

/// What a connection calls with news, from any thread.
pub type CallEar = Box<dyn Fn(CallWord) + Send + Sync>;

/// The network of calls, see [`JsHost::call_host`](crate::JsHost::call_host).
pub trait CallHost: Send + Sync {
    /// Opens a connection, which ends when it is dropped. With `relayed` only by way of servers
    /// that pass on. `None` if there can be no more.
    fn open(&self, relayed: bool, ear: CallEar) -> Option<Box<dyn CallLine>>;
}

/// How a medium of a connection is sent.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CallLimit {
    /// Its name, if there are several.
    pub name: String,
    /// It is sent.
    pub active: bool,
    /// Most bits in a second; 0 is as many as there are.
    pub bits: u32,
    /// A picture is made smaller by this.
    pub scale: f64,
    /// Most pictures in a second; 0 is as many as there are.
    pub rate: f64,
}

/// What becomes of a medium that both sides have agreed on.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CallWire {
    /// The number that the prelude has given it.
    pub line: u32,
    /// Its name in the descriptions.
    pub mid: String,
    /// The track that is sent, 0 for none.
    pub track: u32,
    /// What the other side sends is wanted.
    pub receives: bool,
    /// One for each quality of it.
    pub limits: Vec<CallLimit>,
}

/// A connection.
pub trait CallLine {
    /// Makes a track of what the other side will send for a medium, see [`TrackHost`](crate::TrackHost). `false` if there can be none.
    fn receive(&self, line: u32, sound: bool, track: u32, ear: TrackEar) -> bool {
        let _ = (line, sound, track, ear);
        false
    }
    /// Sends and takes a medium like this from now on.
    fn wire(&self, wire: CallWire) {
        let _ = wire;
    }
    /// Script says something. `false` if that is nothing that may be said, or it is lost.
    fn send(&self, word: CallWord) -> bool;
}

/// Counts what waits as long as it does.
struct Weight(Arc<AtomicUsize>, usize);

impl Drop for Weight {
    fn drop(&mut self) {
        self.0.fetch_sub(self.1, Ordering::Relaxed);
    }
}

/// News for script.
pub(crate) struct CallMail {
    id: u32,
    word: CallWord,
    _weight: Weight,
}

struct Line {
    line: Box<dyn CallLine>,
    /// Messages whose end is still to come, by channel.
    parts: HashMap<u64, Vec<u8>>,
}

/// The connections of a document.
#[derive(Default)]
pub(crate) struct Calls {
    /// Asked for with the first one.
    host: Option<Option<Arc<dyn CallHost>>>,
    lines: HashMap<u32, Line>,
    last: u32,
}

impl Calls {
    /// How many there are.
    pub fn len(&self) -> usize {
        self.lines.len()
    }
}

/// `callOpen(relayed)`: the number of a new connection, 0 if there can be none.
fn open(scope: Scope, args: Args, mut rv: Ret) {
    let shared = ffi::shared(scope);
    rv.set_uint32(open_line(shared, args.get(0).is_true()).unwrap_or(0));
}

fn open_line(shared: &Shared, relayed: bool) -> Option<u32> {
    let (host, id) = {
        let mut players = shared.players.borrow_mut();
        let calls = players.calls.get_or_insert_default();
        if calls.len() >= MAX_CALLS {
            return None;
        }
        calls.last = calls.last.checked_add(1)?;
        (calls.host.clone(), calls.last)
    };
    let host = match host {
        Some(host) => host,
        None => {
            crate::frames::set_waker(shared);
            let host = shared.host.borrow_mut().call_host();
            shared.players.borrow_mut().calls.get_or_insert_default().host = Some(host.clone());
            host
        }
    }?;
    let (mail, waiting, is_lost) = (shared.mail.clone(), Arc::<AtomicUsize>::default(), AtomicBool::new(false));
    let ear = move |word: CallWord| {
        let cost = word.texts.iter().map(String::len).sum::<usize>() + word.numbers.len() * 8 + word.bytes.len() + OVERHEAD;
        if is_lost.load(Ordering::Relaxed) {
            return;
        }
        let before = waiting.fetch_add(cost, Ordering::Relaxed);
        let weight = Weight(waiting.clone(), cost);
        // Script does not keep up, and nobody else can slow the other side down.
        let word = if before + cost > MAX_WAITING { CallWord { what: LOST, ..CallWord::default() } } else { word };
        if word.what == LOST && is_lost.swap(true, Ordering::Relaxed) {
            return;
        }
        mail.push(Mail::Call(CallMail { id, word, _weight: weight }));
    };
    let line = host.open(relayed, Box::new(ear))?;
    shared.players.borrow_mut().calls.get_or_insert_default().lines.insert(id, Line { line, parts: HashMap::new() });
    Some(id)
}

/// The items of a list that the prelude has made.
fn items<T>(scope: &mut v8::PinScope, list: v8::Local<v8::Value>, one: impl Fn(&mut v8::PinScope, v8::Local<v8::Value>) -> Option<T>) -> Option<Vec<T>> {
    let Ok(list) = v8::Local::<v8::Array>::try_from(list) else { return Some(Vec::new()) };
    if list.length() > MAX_ITEMS {
        return None;
    }
    let mut all = Vec::new();
    for i in 0..list.length() {
        let item = list.get_index(scope, i)?;
        all.push(one(scope, item)?);
    }
    Some(all)
}

/// Says something on a line. The host is called without anything borrowed for longer than that.
fn say(shared: &Shared, id: u32, word: CallWord) -> bool {
    let players = shared.players.borrow();
    players.calls.as_ref().and_then(|calls| calls.lines.get(&id)).is_some_and(|line| line.line.send(word))
}

/// `callSay(connection, what, numbers, texts)`: whether it could be said.
fn tell(scope: Scope, args: Args, mut rv: Ret) {
    let id = args.get(0).uint32_value(scope).unwrap_or(0);
    let what = args.get(1).uint32_value(scope).and_then(|w| u8::try_from(w).ok()).unwrap_or(0);
    let numbers = items(scope, args.get(2), |scope, v| Some(v.number_value(scope)? as u64));
    let texts = items(scope, args.get(3), |scope, v| to_text(scope, v));
    let (Some(numbers), Some(texts)) = (numbers, texts) else { return rv.set_bool(false) };
    let done = say(ffi::shared(scope), id, CallWord { what, numbers, texts, bytes: Vec::new() });
    rv.set_bool(done);
}

/// `callSend(connection, channel, data)`: sends a string or the bytes of a view as one message.
/// Returns its length, -1 if it is too long and -2 if the connection is lost.
fn send(scope: Scope, args: Args, mut rv: Ret) {
    let (id, channel) = (args.get(0).uint32_value(scope).unwrap_or(0), args.get(1).uint32_value(scope).unwrap_or(0));
    let data = args.get(2);
    let (binary, bytes) = if let Ok(view) = v8::Local::<v8::ArrayBufferView>::try_from(data) {
        // Before there is a copy.
        if view.byte_length() > MAX_MESSAGE {
            return rv.set_int32(-1);
        }
        let mut bytes = vec![0; view.byte_length()];
        view.copy_contents(&mut bytes);
        (true, bytes)
    } else {
        if v8::Local::<v8::String>::try_from(data).is_ok_and(|s| s.length() > MAX_MESSAGE) {
            return rv.set_int32(-1);
        }
        (false, to_text(scope, data).unwrap_or_default().into_bytes())
    };
    let length = bytes.len();
    if length > MAX_MESSAGE {
        return rv.set_int32(-1);
    }
    let shared = ffi::shared(scope);
    let mut rest = bytes.as_slice();
    loop {
        let (part, later) = rest.split_at_checked(PART).unwrap_or((rest, &[]));
        let word = CallWord { what: SEND, numbers: vec![channel.into(), binary.into(), later.is_empty().into()], texts: Vec::new(), bytes: part.to_vec() };
        if !say(shared, id, word) {
            return rv.set_int32(-2);
        }
        if later.is_empty() {
            return rv.set_int32(length as i32);
        }
        rest = later;
    }
}

/// `callReceive(connection, line, sound)`: the number of a track with what comes, 0 if there is none.
fn receive(scope: Scope, args: Args, mut rv: Ret) {
    let (id, line) = (args.get(0).uint32_value(scope).unwrap_or(0), args.get(1).uint32_value(scope).unwrap_or(0));
    let sound = args.get(2).is_true();
    let shared = ffi::shared(scope);
    let track = capture::make(shared, |_, track, ear| {
        let players = shared.players.borrow();
        let known = players.calls.as_ref().and_then(|calls| calls.lines.get(&id));
        known.is_some_and(|l| l.line.receive(line, sound, track, ear))
    });
    rv.set_uint32(track);
}

/// `callWire(connection, line, mid, track, receives, numbers, names)`: four numbers and a name for each quality.
fn wire(scope: Scope, args: Args, _: Ret) {
    let number = |at| args.get(at).uint32_value(scope).unwrap_or(0);
    let (id, line, track) = (number(0), number(1), number(3));
    let Some(mid) = to_text(scope, args.get(2)) else { return };
    let numbers = items(scope, args.get(5), |scope, v| v.number_value(scope).filter(|n| n.is_finite()));
    let names = items(scope, args.get(6), |scope, v| to_text(scope, v));
    let (Some(numbers), Some(names)) = (numbers, names) else { return };
    let limits = numbers.as_chunks::<4>().0.iter().zip(names).map(|([active, bits, scale, rate], name)| CallLimit {
        name,
        active: *active != 0.0,
        bits: *bits as u32,
        scale: (scale / 1000.0).max(1.0),
        rate: (rate / 1000.0).max(0.0),
    });
    let wire = CallWire { line, mid, track, receives: args.get(4).is_true(), limits: limits.collect() };
    let players = ffi::shared(scope).players.borrow();
    if let Some(l) = players.calls.as_ref().and_then(|calls| calls.lines.get(&id)) {
        l.line.wire(wire);
    }
}

/// `callEnd(connection)`.
fn end(scope: Scope, args: Args, _: Ret) {
    let id = args.get(0).uint32_value(scope).unwrap_or(0);
    let line = ffi::shared(scope).players.borrow_mut().calls.as_mut().and_then(|calls| calls.lines.remove(&id));
    // With nothing borrowed.
    drop(line);
}

/// Hands news to script.
pub(crate) fn deliver(scope: &mut v8::PinScope, mail: CallMail) {
    let CallMail { id, mut word, _weight } = mail;
    {
        let shared = ffi::shared(scope);
        let mut players = shared.players.borrow_mut();
        // It may have been closed meanwhile.
        let Some(line) = players.calls.as_mut().and_then(|calls| calls.lines.get_mut(&id)) else { return };
        if word.what == RECEIVED {
            let [channel, _, last] = word.numbers[..] else { return };
            let whole = line.parts.entry(channel).or_default();
            if whole.len() + word.bytes.len() > MAX_MESSAGE {
                line.parts.remove(&channel);
                return;
            }
            whole.append(&mut word.bytes);
            if last == 0 {
                return;
            }
            word.bytes = line.parts.remove(&channel).unwrap_or_default();
        }
    }
    let numbers: Vec<v8::Local<v8::Value>> = word.numbers.iter().map(|n| v8::Number::new(scope, *n as f64).into()).collect();
    let texts: Vec<v8::Local<v8::Value>> = word.texts.iter().map(|t| js_str(scope, t).into()).collect();
    let is_text = word.what == RECEIVED && word.numbers.get(1) == Some(&0);
    let data: v8::Local<v8::Value> = if is_text {
        js_str(scope, &String::from_utf8_lossy(&word.bytes)).into()
    } else {
        match byte_array(scope, word.bytes) {
            Some(bytes) => bytes.into(),
            None => return,
        }
    };
    let what = v8::Integer::new(scope, word.what.into()).into();
    let (numbers, texts) = (v8::Array::new_with_elements(scope, &numbers).into(), v8::Array::new_with_elements(scope, &texts).into());
    messages::tell(scope, Event::Call, id, &[what, numbers, texts, data]);
}

pub(crate) fn natives_into(s: &v8::PinScope<'_, '_, ()>, natives: Natives) {
    add_native(s, natives, "callOpen", open);
    add_native(s, natives, "callSay", tell);
    add_native(s, natives, "callSend", send);
    add_native(s, natives, "callReceive", receive);
    add_native(s, natives, "callWire", wire);
    add_native(s, natives, "callEnd", end);
}
