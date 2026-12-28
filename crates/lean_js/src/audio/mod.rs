//! Web Audio. The interfaces are in `prelude_audio.js`; here is what they call. Each context has
//! an [`engine`] with its nodes, which computes on a [`thread`] of its own once the context
//! runs; script sends it orders and reads what it leaves behind: the time, the values of
//! parameters, the last samples of an `AnalyserNode`. Loudspeakers and decoders are the host's,
//! see [`AudioHost`].
//!
//! Script numbers contexts, nodes and buffers through the functions here. What it has lost
//! is found by weak references after a garbage collection ([`Audio::sweep`]).

mod clip;
mod engine;
mod fft;
mod nodes;
mod param;
mod thread;
mod worklet;

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};

pub use self::clip::AudioClip;
use self::clip::at_rate;
use self::engine::{kind, ranges, Change, Engine, Extra, Mixing, Order, Port, MAX_CHANNELS, MAX_NODES};
use self::fft::{Fft, Response, Wave};
use self::nodes::{biquad, Curve, Held, Panning, Pcm, Seen, LOOK};
use self::param::{Shown, Step};
use self::thread::{Clock, News, Word};
use crate::bindings::{add_native, throw_dom, Args, Natives, Ret, Scope};
use crate::ffi;
use crate::media::MediaId;
use crate::messages::{self, Event, Mail, Mailbox};
use crate::state::Shared;
use crate::web::byte_array;

/// Contexts of a document that are to be heard, and those that only compute.
const MAX_LIVE: usize = 8;
const MAX_OFFLINE: usize = 32;
/// How many of those compute at once; the others wait for them.
const MAX_RENDERS: usize = 4;
/// Most samples that one of those computes, and that a buffer has.
const MAX_SAMPLES: u64 = 1 << 26;
/// Decodings that wait.
const MAX_JOBS: usize = 1000;

/// An open loudspeaker for two channels. It stays on the thread that has opened it.
pub trait AudioOutput {
    /// Calls `next` for more frames while there is room; that writes interleaved samples and
    /// returns how many frames, 0 for no more now.
    fn fill(&mut self, next: &mut dyn FnMut(&mut [i16]) -> usize);
    /// Frames that have been played.
    fn played(&self) -> u64;
}

/// What a context needs of the host, from any thread. See
/// [`JsHost::audio_host`](crate::JsHost::audio_host).
pub trait AudioHost: Send + Sync {
    /// Opens a loudspeaker; without one, a clock stands in. May wait a moment.
    fn open(&self, rate: f64) -> Option<Box<dyn AudioOutput>> {
        let _ = rate;
        None
    }
    /// Decodes a file. This may take long.
    fn decode(&self, bytes: Vec<u8>) -> Option<AudioClip> {
        let _ = bytes;
        None
    }
    /// A context has been made. `freeze` stops it while the page is frozen; it returns
    /// `false` once it is gone. `None` only checks whether it is still there.
    fn opened(&self, freeze: Box<dyn Fn(Option<bool>) -> bool + Send>) {
        let _ = freeze;
    }
    /// Something has just been given to a loudspeaker that can be heard.
    fn heard(&self) {}
}

struct Nobody;
impl AudioHost for Nobody {}

/// The sound of a player that goes through a context, see
/// [`JsHost::media_tap`](crate::JsHost::media_tap).
pub trait AudioTap: Send + Sync {
    /// Takes the next frames at this rate, two samples for each; returns how many.
    fn read(&self, into: &mut [f32], rate: f64) -> usize;
    /// Whether there is something to take soon.
    fn plays(&self) -> bool;
    /// The player is gone.
    fn is_over(&self) -> bool;
    /// What it calls when there is something to take again.
    fn wakes(&self, wake: Box<dyn Fn() + Send + Sync>) {
        let _ = wake;
    }
}

/// Something for script.
pub(crate) enum AudioMail {
    Process(Box<worklet::Quantum>),
    News(u32, News),
    Decoded(u32, Option<Pcm>),
    RenderFailed(u32),
}

/// What script reads of a node.
struct Node {
    kind: u32,
    object: v8::Weak<v8::Object>,
    params: Vec<Arc<Shown>>,
    look: Option<Look>,
    reduction: Arc<AtomicU32>,
}

/// Of an `AnalyserNode`.
#[derive(Default)]
struct Look {
    seen: Arc<Mutex<Seen>>,
    /// The last spectrum, and when it was made.
    levels: Vec<f32>,
    room: Option<Held>,
    turn: u64,
}

impl Look {
    fn resize(&mut self, count: usize, held: &Arc<AtomicUsize>) -> Option<()> {
        if count > self.levels.capacity() {
            let room = Held::take(held, count * 4)?;
            let mut levels = Vec::with_capacity(count);
            levels.extend_from_slice(&self.levels);
            self.levels = levels;
            self.room = Some(room);
        }
        self.levels.resize(count, 0.0);
        Some(())
    }
}

struct Context {
    object: v8::Weak<v8::Object>,
    /// The host's way to freeze it must not keep it.
    words: Arc<Sender<Word>>,
    /// Until it runs for the first time.
    waits: Option<(Receiver<Word>, Engine)>,
    /// The thread is there, for those who may call it from elsewhere.
    begun: Arc<AtomicBool>,
    held: Arc<AtomicUsize>,
    clock: Arc<Clock>,
    rate: f64,
    channels: usize,
    frames: u64,
    nodes: HashMap<u32, Node>,
    last: u32,
}

impl Context {
    fn order(&mut self, order: Order) {
        let is_lost = matches!(order, Order::Lost(_));
        // Nobody would read them yet, and most replace what was said before.
        if let Some((_, engine)) = &mut self.waits {
            engine.obey(order);
            if is_lost {
                engine.sweep();
            }
            return;
        }
        // One that computes does not look at them any more.
        if self.frames > 0 {
            return;
        }
        let held = Held::small(&self.held);
        // What makes room goes in any case.
        if held.is_some() || is_lost {
            let _ = self.words.send(Word::Order(order, held));
        }
    }

    /// Starts the thread, once.
    fn begin(&mut self, id: u32, host: &Arc<dyn AudioHost>, mail: &Arc<Mailbox>) -> bool {
        let Some((words, engine)) = self.waits.take() else { return true };
        self.begun.store(true, Ordering::Release);
        let (clock, host, mail) = (self.clock.clone(), host.clone(), Arc::downgrade(mail));
        let ear: thread::Ear = Box::new(move |news| {
            if let Some(mail) = mail.upgrade() {
                mail.push(Mail::Audio(AudioMail::News(id, news)));
            }
        });
        spawn("web-audio", move || {
            thread::run(&words, engine, &clock, &host, &ear)
        })
    }
}

#[cfg(test)]
thread_local! {
    static FAIL_START: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn spawn(name: &str, run: impl FnOnce() + Send + 'static) -> bool {
    #[cfg(test)]
    if FAIL_START.get() {
        return false;
    }
    std::thread::Builder::new()
        .name(name.into())
        .stack_size(512 << 10)
        .spawn(lean_sys::same_job(run))
        .is_ok()
}

type Job = (u32, Vec<u8>, f64, Held);

/// Files that wait for being decoded, and whether there is a thread that does it.
#[derive(Default)]
struct Jobs {
    waiting: VecDeque<Job>,
    is_busy: bool,
}

/// All of a document, from its first context or buffer on.
pub(crate) struct Audio {
    host: Arc<dyn AudioHost>,
    held: Arc<AtomicUsize>,
    /// The same for files that wait to be decoded.
    files: Arc<AtomicUsize>,
    contexts: HashMap<u32, Context>,
    /// Those that script has not seen the samples of.
    buffers: HashMap<u32, (Arc<Pcm>, Option<v8::Weak<v8::Object>>)>,
    last: u32,
    jobs: Arc<Mutex<Jobs>>,
    /// Offline contexts that are to compute, with the memory for that, and how many do.
    renders: VecDeque<(u32, Held)>,
    rendering: usize,
}

impl Audio {
    /// Tells the engines what script has lost.
    pub fn sweep(&mut self) {
        self.buffers.retain(|_, (_, object)| object.as_ref().is_none_or(|o| !o.is_empty()));
        self.contexts.retain(|_, c| c.frames == 0 || c.waits.is_none() || !c.object.is_empty());
        for context in self.contexts.values_mut() {
            let mut lost = Vec::new();
            context.nodes.retain(|id, node| {
                let there = !node.object.is_empty();
                if !there {
                    lost.push(*id);
                }
                there
            });
            if !lost.is_empty() {
                context.order(Order::Lost(lost));
            }
        }
    }

    /// Has an offline context compute all it has, once there are not too many that do. `false`
    /// if there is no memory for that.
    fn render(&mut self, id: u32, mail: &Arc<Mailbox>) -> bool {
        let Some(context) = self.contexts.get(&id) else { return false };
        // `open` has checked how many samples that is.
        let bytes = (context.frames as usize).saturating_mul(context.channels * 4);
        let Some(room) = Held::take(&self.held, bytes) else { return false };
        self.renders.push_back((id, room));
        self.render_next(mail);
        true
    }

    fn render_next(&mut self, mail: &Arc<Mailbox>) {
        while self.rendering < MAX_RENDERS {
            let Some((id, room)) = self.renders.pop_front() else { return };
            let Some(context) = self.contexts.get_mut(&id) else { continue };
            if context.begin(id, &self.host, mail) && context.words.send(Word::Render(context.frames, room)).is_ok() {
                self.rendering += 1;
            } else {
                self.contexts.remove(&id);
                mail.push(Mail::Audio(AudioMail::RenderFailed(id)));
            }
        }
    }

    fn new_number(&mut self) -> u32 {
        self.last += 1;
        self.last
    }

    /// Has a file decoded for a context with this rate, on a thread that ends when there is
    /// nothing more to do.
    fn decode(&mut self, number: u32, (bytes, room): (Vec<u8>, Held), rate: f64, mail: &Arc<Mailbox>) -> bool {
        let lock = |jobs: &Arc<Mutex<Jobs>>, f: &mut dyn FnMut(&mut Jobs)| f(&mut jobs.lock().unwrap_or_else(PoisonError::into_inner));
        let (mut job, mut is_busy, mut fits) = (Some((number, bytes, rate, room)), true, false);
        lock(&self.jobs, &mut |jobs| {
            fits = jobs.waiting.len() < MAX_JOBS;
            if fits {
                jobs.waiting.extend(job.take());
                is_busy = std::mem::replace(&mut jobs.is_busy, true);
            }
        });
        if is_busy {
            return fits;
        }
        let (host, held, mail, jobs) = (self.host.clone(), self.held.clone(), Arc::downgrade(mail), self.jobs.clone());
        let run = move || loop {
            let mut next = None;
            lock(&jobs, &mut |jobs| {
                next = jobs.waiting.pop_front();
                jobs.is_busy = next.is_some();
            });
            let Some((number, bytes, rate, _room)) = next else { return };
            let pcm = host.decode(bytes).and_then(|clip| at_rate(&clip, rate, &held));
            let Some(mail) = mail.upgrade() else { return };
            mail.push(Mail::Audio(AudioMail::Decoded(number, pcm)));
        };
        if spawn("audio-files", run) {
            return true;
        }
        // Only this runtime enqueues, and this job found the queue idle.
        lock(&self.jobs, &mut |jobs| {
            jobs.waiting.pop_back();
            jobs.is_busy = false;
        });
        false
    }
}

// ----- for the prelude -----

/// Only numbers are taken for some: script would hear of it if objects were asked.
fn number(scope: &v8::PinScope, args: &Args, i: i32) -> f64 {
    let value = args.get(i);
    if value.is_number() { value.number_value(scope).unwrap_or(0.0) } else { 0.0 }
}

fn whole(scope: &v8::PinScope, args: &Args, i: i32) -> u32 {
    // Too large ones and those below 0 become what is nearest.
    number(scope, args, i) as u32
}

/// `None` for a negative number.
fn maybe(scope: &v8::PinScope, args: &Args, i: i32) -> Option<u32> {
    let value = number(scope, args, i);
    (value >= 0.0).then_some(value as u32)
}

/// The values of a `Float32Array`; the prelude passes nothing else.
fn floats(value: v8::Local<v8::Value>) -> Option<Vec<f32>> {
    let view = v8::Local::<v8::Float32Array>::try_from(value).ok()?;
    let mut bytes = vec![0; view.byte_length()];
    view.copy_contents(&mut bytes);
    Some(bytes.as_chunks::<4>().0.iter().map(|c| f32::from_ne_bytes(*c)).collect())
}

/// A list of those.
fn lists(scope: &v8::PinScope, value: v8::Local<v8::Value>) -> Vec<Vec<f32>> {
    let Ok(list) = v8::Local::<v8::Array>::try_from(value) else { return Vec::new() };
    (0..list.length().min(MAX_CHANNELS as u32)).filter_map(|i| floats(list.get_index(scope, i)?)).collect()
}

/// The factors of an `IIRFilterNode`: two `Float64Array`s.
fn factors(scope: &v8::PinScope, value: v8::Local<v8::Value>, i: u32) -> Option<Vec<f64>> {
    let list = v8::Local::<v8::Array>::try_from(value).ok()?;
    let view = v8::Local::<v8::Float64Array>::try_from(list.get_index(scope, i)?).ok()?;
    let mut bytes = vec![0; view.byte_length().min(20 * 8)];
    view.copy_contents(&mut bytes);
    Some(bytes.as_chunks::<8>().0.iter().map(|c| f64::from_ne_bytes(*c)).collect())
}

/// Their bytes, for script.
fn given<'s>(scope: &v8::PinScope<'s, '_>, values: &[f32]) -> Option<v8::Local<'s, v8::Value>> {
    byte_array(scope, values.iter().flat_map(|v| v.to_ne_bytes()).collect()).map(Into::into)
}

/// Works on what the document has, which is made for that if need be.
fn with<T>(shared: &Shared, f: impl FnOnce(&mut Audio) -> T) -> T {
    let mut players = shared.players.borrow_mut();
    let audio = players.audio.get_or_insert_with(|| {
        let host = shared.host.borrow_mut().audio_host().unwrap_or_else(|| Arc::new(Nobody));
        crate::frames::set_waker(shared);
        let family = shared.ports.borrow().family.clone();
        Box::new(Audio {
            host,
            held: family.sounds.clone(),
            files: family.sound_files.clone(),
            contexts: HashMap::new(),
            buffers: HashMap::new(),
            last: 0,
            jobs: Arc::default(),
            renders: VecDeque::new(),
            rendering: 0,
        })
    });
    f(audio)
}

fn context<T>(scope: &v8::Isolate, id: u32, f: impl FnOnce(&mut Context) -> Option<T>) -> Option<T> {
    with(ffi::shared(scope), |audio| f(audio.contexts.get_mut(&id)?))
}

/// `audioOpen(rate, channels, frames, object)`: the number of a new context, 0 if there are too
/// many. With `frames` it only computes those.
fn open(scope: Scope, args: Args, mut rv: Ret) {
    let Ok(object) = v8::Local::<v8::Object>::try_from(args.get(3)) else {
        return;
    };
    let object = v8::Weak::new(scope, object);
    let (rate, frames) = (number(scope, &args, 0), number(scope, &args, 2) as u64);
    let channels = (whole(scope, &args, 1) as usize).clamp(1, MAX_CHANNELS);
    let fits = (3000.0..=384_000.0).contains(&rate) && frames.saturating_mul(channels as u64) <= MAX_SAMPLES;
    let id = with(ffi::shared(scope), |audio| {
        let most = if frames > 0 { MAX_OFFLINE } else { MAX_LIVE };
        if !fits || audio.contexts.values().filter(|c| (c.frames > 0) == (frames > 0)).count() >= most {
            return 0;
        }
        let (to, words) = channel();
        let words_in = Arc::new(to);
        let mut engine = Engine::new(rate, audio.held.clone());
        engine.quiet = usize::MAX;
        engine.obey(Order::Node { id: 0, kind: kind::DESTINATION, extra: Extra { outputs: channels, ..Extra::default() }, params: Vec::new() });
        let id = audio.new_number();
        if frames == 0 {
            let to = Arc::downgrade(&words_in);
            audio.host.opened(Box::new(move |on| to.upgrade().is_some_and(|to| on.is_none_or(|on| to.send(Word::Freeze(on)).is_ok()))));
        }
        let context = Context {
            object,
            words: words_in,
            waits: Some((words, engine)),
            begun: Arc::default(),
            held: audio.held.clone(),
            clock: Arc::default(),
            rate,
            channels,
            frames,
            nodes: HashMap::new(),
            last: 0,
        };
        audio.contexts.insert(id, context);
        id
    });
    rv.set_uint32(id);
}

/// `audioNode(context, object, kind, inputs, outputs, longest, factors)`: the number of a new
/// node, 0 if there are too many.
fn node(scope: Scope, args: Args, mut rv: Ret) {
    let Ok(object) = v8::Local::<v8::Object>::try_from(args.get(1)) else { return };
    let kind = whole(scope, &args, 2).min(kind::LAST);
    let mut extra = Extra {
        inputs: whole(scope, &args, 3) as usize,
        outputs: whole(scope, &args, 4) as usize,
        most: number(scope, &args, 5),
        ..Extra::default()
    };
    if let (Some(forward), Some(back)) = (factors(scope, args.get(6), 0), factors(scope, args.get(6), 1)) {
        extra.filter = Some((forward, back));
    }
    if kind == kind::WORKLET {
        extra.processor = worklet::Processor::new(scope, &args);
        if extra.processor.is_none() {
            return rv.set_uint32(0);
        }
    }
    let look = (kind == kind::ANALYSER).then(Look::default);
    let reduction = Arc::<AtomicU32>::default();
    extra.seen = look.as_ref().map(|l| l.seen.clone());
    extra.reduction = (kind == kind::COMPRESSOR).then(|| reduction.clone());
    let object = v8::Weak::new(scope, object);
    let id = context(scope, whole(scope, &args, 0), |context| {
        if context.nodes.len() >= MAX_NODES {
            return None;
        }
        let limits = match &mut extra.processor {
            Some(p) => {
                p.offline = context.frames != 0;
                p.ranges.clone()
            }
            None => ranges(kind, context.rate as f32),
        };
        let params: Vec<_> = limits.iter().map(|r| Arc::new(Shown::new(r.0))).collect();
        extra.room = Some(Held::node(&context.held, params.len(), extra.outputs.min(MAX_CHANNELS))?);
        // The first is the destination.
        context.last += 1;
        let id = context.last;
        context.order(Order::Node { id, kind, extra, params: params.clone() });
        context.nodes.insert(id, Node { kind, object, params, look, reduction });
        Some(id)
    });
    rv.set_uint32(id.unwrap_or(0));
}

/// `audioWire(on, context, from, output, to, input, parameter)`: connects or takes apart;
/// what is negative there stands for all, and the parameter for none.
fn wire(scope: Scope, args: Args, _rv: Ret) {
    let [output, to, input, param] = [3, 4, 5, 6].map(|i| maybe(scope, &args, i));
    let from = whole(scope, &args, 2);
    let port = param.map(Port::Param).or(input.map(Port::Input));
    let order = match (args.get(0).is_true(), to, port) {
        (true, Some(to), Some(port)) => Order::Connect { from, output: output.unwrap_or(0), to, port },
        (true, ..) => return,
        (false, ..) => Order::Disconnect { from, output, to: to.map(|to| (to, port)) },
    };
    context(scope, whole(scope, &args, 1), |c| Some(c.order(order)));
}

/// `audioParam(what, context, node, parameter, a, b, c)`, see `prelude_audio.js`.
fn param(scope: Scope, args: Args, mut rv: Ret) {
    let (what, node, param) = (whole(scope, &args, 0), whole(scope, &args, 2), whole(scope, &args, 3));
    let [a, b, c] = [4, 5, 6].map(|i| number(scope, &args, i));
    let curve = if what == 6 { floats(args.get(4)) } else { None };
    let answer = context(scope, whole(scope, &args, 1), |context| {
        let known = context.nodes.get(&node)?;
        let shown = known.params.get(param as usize)?;
        let change = match what {
            0 => return Some(shown.get()),
            1 => Change::Value(a as f32, shown.set(a as f32)),
            2 => Change::Plan(b, Step::Set(a as f32)),
            3 => Change::Plan(b, Step::Linear(a as f32)),
            4 => Change::Plan(b, Step::Exponential(a as f32)),
            5 => Change::Plan(b, Step::Target { to: a as f32, tau: c }),
            6 => Change::Plan(b, Step::Curve { values: Curve::take(&context.held, curve?)?, length: c }),
            7 => Change::Cancel(b, false),
            8 => Change::Cancel(b, true),
            9 => Change::Slow(a != 0.0),
            _ => {
                let range = *ranges(known.kind, context.rate as f32).get(param as usize)?;
                return Some(if what == 10 { range.1 } else { range.2 });
            }
        };
        context.order(Order::Param { node, param, change });
        None
    });
    if let Some(value) = answer {
        rv.set_double(f64::from(value));
    }
}

/// `audioDo(what, context, node, a, b, c, …)`, see `prelude_audio.js`.
fn act(scope: Scope, args: Args, mut rv: Ret) {
    let (what, id, node) = (whole(scope, &args, 0), whole(scope, &args, 1), whole(scope, &args, 2));
    let n: [f64; 7] = [3, 4, 5, 6, 7, 8, 9].map(|i| number(scope, &args, i));
    let shared = ffi::shared(scope);
    let order = match what {
        0 => Order::Mix(node, Mixing { count: n[0] as usize, mode: n[1] as u32, is_discrete: n[2] != 0.0 }),
        1 => Order::Type(node, n[0] as u32),
        2 => Order::Loop(node, n[0] != 0.0, n[1], n[2]),
        3 => Order::Start { node, at: n[0], offset: n[1], length: (n[2] >= 0.0).then_some(n[2]) },
        4 => Order::Stop(node, n[0]),
        5 => Order::Panning(node, Panning { model: n[0] as u32, reference: n[1], most: n[2], rolloff: n[3], inner: n[4], outer: n[5], outside: n[6] }),
        6 => {
            // Nothing is heard before the user has done something in the document.
            let now = shared.now();
            let may = n[0] == 0.0 || shared.state.borrow().live.activation(now).0;
            if !may {
                return rv.set_bool(false);
            }
            let done = with(shared, |audio| {
                let Audio { contexts, host, .. } = audio;
                let on = n[0] != 0.0;
                contexts.get_mut(&id).is_some_and(|c| {
                    // One that has never run rests already.
                    (!on && c.waits.is_some()) || ((!on || c.begin(id, host, &shared.mail)) && c.words.send(Word::Run(on)).is_ok())
                })
            });
            if !done {
                with(shared, |audio| drop(audio.contexts.remove(&id)));
                return rv.set_null();
            }
            return rv.set_bool(true);
        }
        7 => return with(shared, |audio| drop(audio.contexts.remove(&id))),
        8 => {
            let done = with(shared, |audio| audio.render(id, &shared.mail));
            return rv.set_bool(done);
        }
        9 => {
            let time = context(scope, id, |c| Some(c.clock.frame(c.rate) as f64 / c.rate));
            return rv.set_double(time.unwrap_or(0.0));
        }
        10 => {
            let down = context(scope, id, |c| Some(f32::from_bits(c.nodes.get(&node)?.reduction.load(Ordering::Relaxed))));
            return rv.set_double(f64::from(down.unwrap_or(0.0)));
        }
        13 => {
            let Some(feed) = crate::capture::feed(shared, n[0] as u32) else {
                return;
            };
            let Some(to) = context(scope, id, |c| Some(Arc::downgrade(&c.words))) else {
                return;
            };
            feed.wakes(Box::new(move || {
                if let Some(to) = to.upgrade() {
                    let _ = to.send(Word::Wake);
                }
            }));
            Order::Stream(node, feed)
        }
        11 | 12 => {
            let id_of = n[0] as u32;
            let tap = if what == 11 { shared.host.borrow_mut().media_tap(MediaId(id_of)) } else { crate::capture::tap(shared, id_of) };
            let Some(tap) = tap else { return };
            let Some((to, begun)) = context(scope, id, |c| Some((Arc::downgrade(&c.words), c.begun.clone()))) else { return };
            tap.wakes(Box::new(move || {
                if let Some(to) = to.upgrade().filter(|_| begun.load(Ordering::Acquire)) {
                    let _ = to.send(Word::Wake);
                }
            }));
            Order::Tap(node, tap)
        }
        14 => {
            let list: Vec<v8::Local<v8::Value>> = biquad(n[0] as u32, n[1], n[2], n[3]).iter().map(|v| v8::Number::new(scope, *v).into()).collect();
            return rv.set(v8::Array::new_with_elements(scope, &list).into());
        }
        _ => return,
    };
    context(scope, id, |c| Some(c.order(order)));
}

/// `audioData(what, context, node, lists, extra)`: samples (0, with their rate), those of a
/// buffer that script has not seen (1), the response of a room (2, with whether it is left as
/// it is), a curve (3), a wave (4, the same). `false` if there is no memory for it.
fn data(scope: Scope, args: Args, mut rv: Ret) {
    let (what, id, node, extra) = (whole(scope, &args, 0), whole(scope, &args, 1), whole(scope, &args, 2), number(scope, &args, 4));
    let mut channels = lists(scope, args.get(3));
    let buffer = whole(scope, &args, 3);
    let bytes = |channels: &[Vec<f32>]| channels.iter().map(|c| c.len() * 4).sum::<usize>();
    let done = with(ffi::shared(scope), |audio| {
        let Audio { contexts, buffers, held, .. } = audio;
        let Some(context) = contexts.get_mut(&id) else { return true };
        // An own buffer that script has not seen goes for a room as well.
        let known = if what == 1 || what == 2 { buffers.get(&buffer) } else { None };
        context.order(match what {
            0 if channels.is_empty() => Order::Samples(node, None),
            0 => {
                let Some(held) = Held::take(held, bytes(&channels)) else { return false };
                Order::Samples(node, Some(Arc::new(Pcm { rate: extra as f32, channels, held })))
            }
            1 => Order::Samples(node, known.map(|b| b.0.clone())),
            2 => {
                let channels = known.map_or(&channels, |b| &b.0.channels);
                let frames = channels.iter().map(Vec::len).max().unwrap_or(0);
                if frames == 0 {
                    Order::Response(node, None, None)
                } else {
                    // Longer rooms would take all of a processor.
                    if frames as f64 > 30.0 * context.rate {
                        return false;
                    }
                    let Some(held) = Held::take(held, Response::bytes(frames, channels.len()).saturating_mul(3)) else { return false };
                    Order::Response(node, Some(Arc::new(Response::new(channels, context.rate as f32, extra == 0.0))), Some(held))
                }
            }
            3 => match channels.pop().map(|values| Curve::take(held, values)) {
                Some(None) => return false,
                curve => Order::Curve(node, curve.flatten()),
            },
            _ => {
                let Some(held) = Held::take(held, Wave::BYTES) else { return false };
                let part = |i: usize| channels.get(i).and_then(|c| c.get(1..)).unwrap_or_default();
                Order::Wave(node, Arc::new(Wave::new(part(0), part(1), extra == 0.0, Some(held))))
            }
        });
        true
    });
    rv.set_bool(done);
}

/// `audioBuffer(what, number, …)`: the bytes of a channel (0), forgets it (1), ties it to an
/// object (2).
fn buffer(scope: Scope, args: Args, mut rv: Ret) {
    let (what, id, extra) = (whole(scope, &args, 0), whole(scope, &args, 1), args.get(2));
    let object = v8::Local::<v8::Object>::try_from(extra).ok().map(|o| v8::Weak::new(scope, o));
    let channel = whole(scope, &args, 2) as usize;
    let pcm = with(ffi::shared(scope), |audio| match what {
        0 => audio.buffers.get(&id).map(|b| b.0.clone()),
        1 => {
            audio.buffers.remove(&id);
            None
        }
        _ => {
            if let Some(buffer) = audio.buffers.get_mut(&id) {
                buffer.1 = object;
            }
            None
        }
    });
    if let Some(bytes) = pcm.and_then(|pcm| given(scope, pcm.channels.get(channel)?)) {
        rv.set(bytes);
    }
}

/// `audioLook(context, node, what, size, smoothing)`: the last samples (0) or their spectrum
/// in decibels (1).
fn look(scope: Scope, args: Args, mut rv: Ret) {
    let (id, node, what) = (whole(scope, &args, 0), whole(scope, &args, 1), whole(scope, &args, 2));
    let size = (whole(scope, &args, 3) as usize).clamp(32, LOOK).next_power_of_two();
    let smoothing = number(scope, &args, 4) as f32;
    let values = context(scope, id, |context| {
        let look = context.nodes.get_mut(&node)?.look.as_mut()?;
        let (mut last, turn) = {
            let seen = look.seen.lock().unwrap_or_else(PoisonError::into_inner);
            if what == 1 && seen.turn == look.turn && look.levels.len() == size / 2 {
                return Some(decibels(&look.levels));
            }
            (seen.last(size), seen.turn)
        };
        if what == 0 {
            return Some(last);
        }
        look.resize(size / 2, &context.held)?;
        for (i, v) in last.iter_mut().enumerate() {
            // The window of Blackman.
            let x = std::f32::consts::TAU * i as f32 / size as f32;
            *v *= 0.42 - 0.5 * x.cos() + 0.08 * (2.0 * x).cos();
        }
        let mut im = vec![0.0; size];
        Fft::new(size).run(&mut last, &mut im, false);
        for (level, (re, im)) in look.levels.iter_mut().zip(last.iter().zip(&im)) {
            let new = smoothing * *level + (1.0 - smoothing) * re.hypot(*im) / size as f32;
            *level = if new.is_finite() { new } else { 0.0 };
        }
        look.turn = turn;
        Some(decibels(&look.levels))
    });
    if let Some(bytes) = values.and_then(|values| given(scope, &values)) {
        rv.set(bytes);
    }
}

fn decibels(levels: &[f32]) -> Vec<f32> {
    levels.iter().map(|v| 20.0 * v.log10()).collect()
}

/// `audioDecode(buffer, rate)`: takes the bytes away from an `ArrayBuffer`. The number that the
/// answer has, 0 if there is too much to do.
fn decode(scope: Scope, args: Args, mut rv: Ret) {
    let Ok(buffer) = v8::Local::<v8::ArrayBuffer>::try_from(args.get(0)) else { return };
    if buffer.was_detached() {
        return throw_dom(scope, "DataCloneError", "the buffer has been taken before");
    }
    let shared = ffi::shared(scope);
    // Before there is a copy.
    let Some(room) = with(shared, |audio| Held::take(&audio.files, buffer.byte_length())) else { return rv.set_uint32(0) };
    let bytes = v8::Uint8Array::new(scope, buffer, 0, buffer.byte_length()).map(|view| {
        let mut bytes = vec![0; view.byte_length()];
        view.copy_contents(&mut bytes);
        bytes
    });
    if !buffer.is_detachable() || buffer.detach(None).is_none() {
        return throw_dom(scope, "DataCloneError", "the buffer cannot be taken");
    }
    let rate = number(scope, &args, 1);
    let id = with(shared, |audio| {
        let id = audio.new_number();
        if audio.decode(id, (bytes.unwrap_or_default(), room), rate, &shared.mail) { id } else { 0 }
    });
    rv.set_uint32(id);
}

/// Hands news to script.
pub(crate) fn deliver(scope: &mut v8::PinScope, mail: AudioMail) {
    let (id, more): (u32, Vec<v8::Local<v8::Value>>) = match mail {
        AudioMail::Process(job) => return worklet::deliver(scope, job),
        AudioMail::News(id, News::Ended(nodes)) => {
            let list: Vec<v8::Local<v8::Value>> = nodes.into_iter().map(|n| v8::Integer::new_from_unsigned(scope, n).into()).collect();
            (id, vec![v8::Integer::new(scope, 0).into(), v8::Array::new_with_elements(scope, &list).into()])
        }
        AudioMail::News(id, news) => {
            let shared = ffi::shared(scope);
            with(shared, |audio| {
                audio.contexts.remove(&id);
                audio.rendering = audio.rendering.saturating_sub(1);
                audio.render_next(&shared.mail);
            });
            let News::Rendered(channels, room) = news else {
                let failed = v8::Integer::new(scope, 4).into();
                messages::tell(scope, Event::Audio, id, &[failed]);
                return;
            };
            // One after the other, so that only one is there twice.
            let list: Vec<v8::Local<v8::Value>> = channels.into_iter().filter_map(|c| given(scope, &c)).collect();
            drop(room);
            (id, vec![v8::Integer::new(scope, 1).into(), v8::Array::new_with_elements(scope, &list).into()])
        }
        AudioMail::RenderFailed(id) => (id, vec![v8::Integer::new(scope, 5).into()]),
        AudioMail::Decoded(id, None) => (id, vec![v8::Integer::new(scope, 3).into()]),
        AudioMail::Decoded(id, Some(pcm)) => {
            let sizes = [2, pcm.channels.len() as u32, pcm.channels.first().map_or(0, Vec::len) as u32];
            with(ffi::shared(scope), |audio| audio.buffers.insert(id, (Arc::new(pcm), None)));
            (id, sizes.iter().map(|n| v8::Integer::new_from_unsigned(scope, *n).into()).collect())
        }
    };
    messages::tell(scope, Event::Audio, id, &more);
}

pub(crate) fn natives_into(s: &v8::PinScope<'_, '_, ()>, natives: Natives) {
    add_native(s, natives, "audioOpen", open);
    add_native(s, natives, "audioNode", node);
    add_native(s, natives, "audioWire", wire);
    add_native(s, natives, "audioParam", param);
    add_native(s, natives, "audioDo", act);
    add_native(s, natives, "audioData", data);
    add_native(s, natives, "audioBuffer", buffer);
    add_native(s, natives, "audioLook", look);
    add_native(s, natives, "audioDecode", decode);
}

#[test]
fn failed_thread_starts_reject_jobs_and_free_the_queue() {
    let doc = lean_dom::parse_html(b"<p>", None);
    let mut js = crate::JsRuntime::new(
        Default::default(),
        Box::new(crate::ConsoleHost),
        doc,
        "https://example.com/",
    )
    .unwrap();
    FAIL_START.set(true);
    let result = js.eval("var errors = [], c = new OfflineAudioContext(1, 128, 8000);
        c.startRendering().catch(e => errors.push(e.name));
        for (let i = 0; i < 2; i++) c.decodeAudioData(new ArrayBuffer(8)).catch(e => errors.push(e.name))", "");
    FAIL_START.set(false);
    result.unwrap();
    js.run_until_idle(std::time::Duration::from_secs(1));
    assert_eq!(
        js.eval("errors.sort().join()", "").unwrap().to_string(),
        "EncodingError,EncodingError,OperationError"
    );
    with(js.shared(), |audio| {
        assert!(audio.contexts.is_empty());
        assert_eq!(audio.files.load(Ordering::Relaxed), 0);
        assert_eq!(audio.held.load(Ordering::Relaxed), 0);
        let jobs = audio.jobs.lock().unwrap();
        assert!(!jobs.is_busy && jobs.waiting.is_empty());
    });
}

#[test]
fn live_start_failure_rejects_all_resumes_and_releases_the_context() {
    let doc = lean_dom::parse_html(b"<p>", None);
    let mut js = crate::JsRuntime::new(
        Default::default(),
        Box::new(crate::ConsoleHost),
        doc,
        "https://example.com/",
    )
    .unwrap();
    js.eval(
        "var errors = [], c = new AudioContext();
        c.resume().catch(e => errors.push(e.name));
        c.resume().catch(e => errors.push(e.name))",
        "",
    )
    .unwrap();
    FAIL_START.set(true);
    js.user_activated();
    let result = js.eval("c.resume().catch(e => errors.push(e.name))", "");
    FAIL_START.set(false);
    result.unwrap();
    js.run_until_idle(std::time::Duration::from_secs(1));
    assert_eq!(
        js.eval("[c.state, c.currentTime, ...errors].join()", "")
            .unwrap()
            .to_string(),
        "closed,0,OperationError,OperationError,OperationError"
    );
    with(js.shared(), |audio| assert!(audio.contexts.is_empty()));
}
