//! The nodes of one context and what they compute, block by block.

use std::collections::HashMap;
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex};

use super::fft::{Response, Wave};
use super::nodes::{Bus, Compressor, Curve, Delay, Filter, Held, Kind, Listener, Moment, Oscillator, Panning, Pcm, Player, Seen, Times};
use super::param::{Block, Param, Shown, Step, BLOCK};
use super::AudioTap;

/// Most nodes and connections of a context.
pub(crate) const MAX_NODES: usize = 20_000;
pub(crate) const MAX_WIRES: usize = 100_000;
/// Most channels of anything.
pub(crate) const MAX_CHANNELS: usize = 32;

/// The numbers of kinds, as `prelude_audio.js` has them.
pub(crate) mod kind {
    pub const DESTINATION: u32 = 0;
    pub const LISTENER: u32 = 1;
    pub const GAIN: u32 = 2;
    pub const PLAYER: u32 = 3;
    pub const OSCILLATOR: u32 = 4;
    pub const CONSTANT: u32 = 5;
    pub const BIQUAD: u32 = 6;
    pub const IIR: u32 = 7;
    pub const ANALYSER: u32 = 8;
    pub const STEREO: u32 = 9;
    pub const PANNER: u32 = 10;
    pub const COMPRESSOR: u32 = 11;
    pub const DELAY: u32 = 12;
    pub const CONVOLVER: u32 = 13;
    pub const SHAPER: u32 = 14;
    pub const SPLITTER: u32 = 15;
    pub const MERGER: u32 = 16;
    pub const MEDIA: u32 = 17;
    pub const WORKLET: u32 = 18;
    pub const LAST: u32 = WORKLET;
}

/// Of one parameter: at first, least, most, and whether it has one value for a block.
pub(crate) type Range = (f32, f32, f32, bool);

/// Those of a kind, in the order that script numbers them. `rate` is that of the context.
pub(crate) fn ranges(kind: u32, rate: f32) -> Vec<Range> {
    const ALL: (f32, f32) = (f32::MIN, f32::MAX);
    let free = |first: f32, slow: bool| (first, ALL.0, ALL.1, slow);
    // 1200 * log2 of the largest number.
    let detune = (0.0, -153_600.0, 153_600.0);
    match kind {
        kind::LISTENER => [0.0, 0.0, 0.0, 0.0, 0.0, -1.0, 0.0, 1.0, 0.0].map(|v| free(v, true)).into(),
        kind::GAIN | kind::CONSTANT => vec![free(1.0, false)],
        kind::PLAYER => vec![free(1.0, true), (detune.0, detune.1, detune.2, true)],
        kind::OSCILLATOR => vec![(440.0, -rate / 2.0, rate / 2.0, false), (detune.0, detune.1, detune.2, false)],
        kind::BIQUAD => vec![(350.0, 0.0, rate / 2.0, false), (detune.0, detune.1, detune.2, false), free(1.0, false), (0.0, ALL.0, 1541.0, false)],
        kind::STEREO => vec![(0.0, -1.0, 1.0, false)],
        kind::PANNER => [0.0, 0.0, 0.0, 1.0, 0.0, 0.0].map(|v| free(v, true)).into(),
        kind::COMPRESSOR => vec![(-24.0, -100.0, 0.0, true), (30.0, 0.0, 40.0, true), (12.0, 1.0, 20.0, true), (0.003, 0.0, 1.0, true), (0.25, 0.0, 1.0, true)],
        kind::DELAY => vec![(0.0, 0.0, 180.0, false)],
        _ => Vec::new(),
    }
}

/// What a new node has besides its kind.
#[derive(Default)]
pub(crate) struct Extra {
    pub processor: Option<Box<super::worklet::Processor>>,
    /// For some kinds; else 1.
    pub inputs: usize,
    pub outputs: usize,
    /// The longest delay in seconds.
    pub most: f64,
    pub filter: Option<(Vec<f64>, Vec<f64>)>,
    pub seen: Option<Arc<Mutex<Seen>>>,
    pub reduction: Option<Arc<std::sync::atomic::AtomicU32>>,
    /// What the node itself is counted with.
    pub room: Option<Held>,
}

#[derive(Debug)]
pub(crate) enum Change {
    Value(f32, u32),
    Plan(f64, Step),
    Cancel(f64, bool),
    Slow(bool),
}

/// How the channels of an input are counted: 0 the most that come, 1 that but no more than
/// `count`, 2 `count`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Mixing {
    pub count: usize,
    pub mode: u32,
    pub is_discrete: bool,
}

/// The input of a node, or a parameter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Port {
    Input(u32),
    Param(u32),
}

pub(crate) enum Order {
    Node { id: u32, kind: u32, extra: Extra, params: Vec<Arc<Shown>> },
    /// Script cannot reach these any more.
    Lost(Vec<u32>),
    Connect { from: u32, output: u32, to: u32, port: Port },
    /// All that fits.
    Disconnect { from: u32, output: Option<u32>, to: Option<(u32, Option<Port>)> },
    Param { node: u32, param: u32, change: Change },
    Mix(u32, Mixing),
    /// Of a filter or a wave.
    Type(u32, u32),
    Wave(u32, Arc<Wave>),
    Samples(u32, Option<Arc<Pcm>>),
    Loop(u32, bool, f64, f64),
    Start { node: u32, at: f64, offset: f64, length: Option<f64> },
    Stop(u32, f64),
    Response(u32, Option<Arc<Response>>, Option<Held>),
    Curve(u32, Option<Arc<Curve>>),
    Panning(u32, Panning),
    Tap(u32, Arc<dyn AudioTap>),
    Stream(u32, Arc<dyn crate::TrackFeed>),
}

struct Node {
    id: u32,
    kind: Kind,
    params: Vec<Param>,
    mixing: Mixing,
    /// For each input the places of nodes and their outputs.
    inputs: Vec<Vec<(usize, u32)>>,
    outs: Vec<Bus>,
    /// The places of those that take from it, once for each connection.
    targets: Vec<usize>,
    is_lost: bool,
    /// Part of a loop: it gives out before it takes in.
    is_early: bool,
    /// Part of a loop without a delay, which is not to be heard.
    is_mute: bool,
    /// Blocks since something came in.
    quiet: usize,
    /// What a room takes.
    held: Option<Held>,
    _room: Option<Held>,
}

impl Node {
    /// All that comes to it.
    fn wires(&self) -> impl Iterator<Item = &(usize, u32)> {
        self.inputs.iter().chain(self.params.iter().map(|p| &p.inputs)).flatten()
    }

    fn is_source(&self) -> bool {
        matches!(self.kind, Kind::Player(_) | Kind::Oscillator(_) | Kind::Constant(_))
    }
}

pub(crate) struct Engine {
    pub rate: f64,
    /// Frames computed so far.
    pub frame: u64,
    nodes: Vec<Option<Box<Node>>>,
    free: Vec<usize>,
    places: HashMap<u32, usize>,
    order: Vec<usize>,
    is_changed: bool,
    lost: bool,
    held: Arc<AtomicUsize>,
    /// Sources that are over since this was last looked at.
    pub ended: Vec<u32>,
    pub worklet_failed: bool,
    /// Blocks since something was to be heard.
    pub quiet: usize,
    wires: usize,
}

impl Engine {
    pub fn new(rate: f64, held: Arc<AtomicUsize>) -> Engine {
        Engine {
            rate,
            frame: 0,
            nodes: Vec::new(),
            free: Vec::new(),
            places: HashMap::new(),
            order: Vec::new(),
            is_changed: false,
            lost: false,
            held,
            ended: Vec::new(),
            worklet_failed: false,
            quiet: 0,
            wires: 0,
        }
    }

    pub fn now(&self) -> f64 {
        self.frame as f64 / self.rate
    }

    fn node(&mut self, id: u32) -> Option<&mut Node> {
        let place = *self.places.get(&id)?;
        self.nodes.get_mut(place)?.as_deref_mut()
    }

    pub fn obey(&mut self, order: Order) {
        let now = self.now();
        match order {
            Order::Node { id, kind, extra, params } => self.add(id, kind, extra, params),
            Order::Lost(ids) => {
                self.lost = true;
                for id in ids {
                    if let Some(node) = self.node(id) {
                        node.is_lost = true;
                    }
                }
            }
            Order::Connect { from, output, to, port } => self.connect(from, output, to, port),
            Order::Disconnect { from, output, to } => self.disconnect(from, output, to),
            Order::Param { node, param, change } => {
                let held = Held::small(&self.held);
                let Some(param) = self.node(node).and_then(|n| n.params.get_mut(param as usize)) else { return };
                match change {
                    Change::Value(..) | Change::Plan(..) if held.is_none() => {}
                    Change::Value(value, turn) => param.set(value, now, turn, held),
                    Change::Plan(at, step) => param.add(at.max(now), step, now, held),
                    Change::Cancel(at, holds) => param.cancel(at.max(now), holds),
                    Change::Slow(is_slow) => param.is_slow = is_slow,
                }
            }
            Order::Mix(id, mixing) => {
                if let Some(node) = self.node(id) {
                    node.mixing = Mixing { count: mixing.count.clamp(1, MAX_CHANNELS), ..mixing };
                }
            }
            Order::Type(id, which) => match self.node(id).map(|n| &mut n.kind) {
                Some(Kind::Filter(filter)) => filter.kind = which,
                Some(Kind::Oscillator(oscillator)) => oscillator.wave = (which > 0).then(|| Wave::known(which)),
                _ => {}
            },
            Order::Wave(id, wave) => {
                if let Some(Kind::Oscillator(oscillator)) = self.node(id).map(|n| &mut n.kind) {
                    oscillator.wave = Some(wave);
                }
            }
            Order::Samples(id, pcm) => self.player(id, |p| p.pcm = pcm),
            Order::Loop(id, on, from, to) => self.player(id, |p| (p.loops, p.ends) = (on, (from, to))),
            Order::Start { node, at, offset, length } => {
                self.player(node, |p| (p.offset, p.length) = (offset, length));
                if let Some(times) = self.node(node).and_then(|n| n.kind.times()) {
                    times.start = Some(at.max(now));
                }
            }
            Order::Stop(id, at) => {
                if let Some(times) = self.node(id).and_then(|n| n.kind.times()) {
                    times.stop = Some(at);
                }
            }
            Order::Response(id, response, held) => {
                if let Some(node) = self.node(id) {
                    (node.kind, node.held) = (Kind::room(response), held);
                }
            }
            Order::Curve(id, curve) => {
                if let Some(Kind::Shaper(own)) = self.node(id).map(|n| &mut n.kind) {
                    *own = curve;
                }
            }
            Order::Panning(id, panning) => {
                if let Some(Kind::Panner(own, _)) = self.node(id).map(|n| &mut n.kind) {
                    *own = panning;
                }
            }
            Order::Stream(id, feed) => {
                if let Some(node) = self
                    .node(id)
                    .filter(|n| n.id != 0 && matches!(n.kind, Kind::Through))
                {
                    node.kind = Kind::Stream(super::nodes::Stream::new(feed));
                }
            }
            Order::Tap(id, tap) => {
                if let Some(Kind::Media(taps)) = self.node(id).map(|n| &mut n.kind) {
                    taps.retain(|t| !t.is_over());
                    taps.push(tap);
                }
            }
        }
    }

    fn player(&mut self, id: u32, change: impl FnOnce(&mut Player)) {
        if let Some(Kind::Player(player)) = self.node(id).map(|n| &mut n.kind) {
            change(player);
        }
    }

    fn add(&mut self, id: u32, number: u32, extra: Extra, shown: Vec<Arc<Shown>>) {
        let limits = extra.processor.as_ref().map_or_else(|| ranges(number, self.rate as f32), |p| p.ranges.clone());
        let kind = match number {
            kind::WORKLET => match extra.processor {
                Some(p) => Kind::Worklet(p),
                None => return,
            },
            kind::DESTINATION => Kind::Through,
            kind::LISTENER => Kind::Listener,
            kind::GAIN => Kind::Gain,
            kind::PLAYER => Kind::Player(Box::default()),
            kind::OSCILLATOR => Kind::Oscillator(Oscillator::default()),
            kind::CONSTANT => Kind::Constant(Times::default()),
            kind::BIQUAD => Kind::Filter(Filter::default()),
            kind::IIR => {
                let (forward, back) = extra.filter.unwrap_or_default();
                Kind::Filter(Filter::of(forward, back))
            }
            kind::ANALYSER => Kind::Analyser(extra.seen.unwrap_or_default()),
            kind::STEREO => Kind::Stereo,
            kind::PANNER => {
                let start = Panning { model: 1, reference: 1.0, most: 10_000.0, rolloff: 1.0, inner: 360.0, outer: 360.0, outside: 0.0 };
                Kind::Panner(start, None)
            }
            kind::COMPRESSOR => Kind::Compressor(Compressor::new(extra.reduction.unwrap_or_default())),
            kind::DELAY => Kind::Delay(Delay::new(extra.most)),
            kind::CONVOLVER => Kind::Convolver(None, 0),
            kind::SHAPER => Kind::Shaper(None),
            kind::SPLITTER => Kind::Splitter,
            kind::MERGER => Kind::Merger,
            kind::MEDIA => Kind::Media(Vec::new()),
            _ => return,
        };
        let params = limits.into_iter().zip(shown).map(|((_, min, max, slow), shown)| Param::new(shown, min, max, slow));
        let mixing = match number {
            kind::STEREO | kind::PANNER | kind::COMPRESSOR | kind::CONVOLVER => Mixing { count: 2, mode: 1, is_discrete: false },
            kind::DESTINATION => Mixing { count: extra.outputs.clamp(1, MAX_CHANNELS), mode: 2, is_discrete: false },
            kind::MERGER => Mixing { count: 1, mode: 2, is_discrete: false },
            kind::SPLITTER => Mixing { count: extra.outputs.clamp(1, MAX_CHANNELS), mode: 2, is_discrete: true },
            _ => Mixing { count: 2, mode: 0, is_discrete: false },
        };
        let outputs = match number {
            kind::WORKLET => extra.outputs.min(8),
            kind::SPLITTER => extra.outputs.clamp(1, MAX_CHANNELS),
            _ => 1,
        };
        let inputs = match number {
            kind::WORKLET => extra.inputs.min(8),
            kind::MERGER => extra.inputs.clamp(1, MAX_CHANNELS),
            kind::PLAYER | kind::OSCILLATOR | kind::CONSTANT | kind::MEDIA | kind::LISTENER => 0,
            _ => 1,
        };
        let node = Box::new(Node {
            id,
            kind,
            params: params.collect(),
            mixing,
            inputs: vec![Vec::new(); inputs],
            outs: vec![Bus::default(); outputs],
            targets: Vec::new(),
            is_lost: false,
            is_early: false,
            is_mute: false,
            // Nothing has ever come in.
            quiet: usize::MAX,
            held: None,
            _room: extra.room,
        });
        let place = self.free.pop().unwrap_or_else(|| {
            self.nodes.push(None);
            self.nodes.len() - 1
        });
        self.nodes[place] = Some(node);
        self.places.insert(id, place);
        self.is_changed = true;
    }

    fn connect(&mut self, from: u32, output: u32, to: u32, port: Port) {
        let (Some(&source), Some(&target)) = (self.places.get(&from), self.places.get(&to)) else { return };
        let has_output = self.nodes[source].as_ref().is_some_and(|n| (output as usize) < n.outs.len());
        let Some(node) = self.nodes[target].as_mut().filter(|_| has_output && self.wires < MAX_WIRES) else { return };
        let wires = match port {
            Port::Input(i) => node.inputs.get_mut(i as usize),
            Port::Param(i) => node.params.get_mut(i as usize).map(|p| &mut p.inputs),
        };
        let Some(wires) = wires.filter(|w| !w.contains(&(source, output))) else { return };
        wires.push((source, output));
        if let Some(node) = &mut self.nodes[source] {
            node.targets.push(target);
        }
        self.wires += 1;
        self.is_changed = true;
    }

    fn disconnect(&mut self, from: u32, output: Option<u32>, to: Option<(u32, Option<Port>)>) {
        let Some(&source) = self.places.get(&from) else { return };
        let mut targets = self.nodes[source].as_ref().map(|n| n.targets.clone()).unwrap_or_default();
        targets.sort_unstable();
        targets.dedup();
        for target in targets {
            let Some(node) = &mut self.nodes[target] else { continue };
            if to.is_some_and(|(id, _)| id != node.id) {
                continue;
            }
            let port = to.and_then(|(_, port)| port);
            let goes = |wire: &(usize, u32)| wire.0 == source && output.is_none_or(|o| o == wire.1);
            let mut gone = 0;
            let mut look = |wires: &mut Vec<(usize, u32)>, own: Port| {
                if port.is_none_or(|p| p == own) {
                    let before = wires.len();
                    wires.retain(|w| !goes(w));
                    gone += before - wires.len();
                }
            };
            for (i, wires) in node.inputs.iter_mut().enumerate() {
                look(wires, Port::Input(i as u32));
            }
            for (i, param) in node.params.iter_mut().enumerate() {
                look(&mut param.inputs, Port::Param(i as u32));
            }
            self.wires -= gone;
            if let Some(node) = &mut self.nodes[source] {
                for _ in 0..gone {
                    if let Some(i) = node.targets.iter().position(|t| *t == target) {
                        node.targets.swap_remove(i);
                    }
                }
            }
        }
        self.is_changed = true;
    }

    fn remove(&mut self, place: usize) {
        let Some(node) = self.nodes[place].as_ref() else { return };
        let id = node.id;
        // First what goes out: a node that feeds itself is not among its own sources then.
        self.disconnect(id, None, None);
        let mut sources: Vec<usize> = self.nodes[place].iter().flat_map(|n| n.wires()).map(|w| w.0).collect();
        self.wires -= sources.len();
        sources.sort_unstable();
        sources.dedup();
        for source in sources {
            if let Some(node) = &mut self.nodes[source] {
                node.targets.retain(|t| *t != place);
            }
        }
        self.nodes[place] = None;
        self.free.push(place);
        self.places.remove(&id);
        self.is_changed = true;
    }

    /// Lets go of what script cannot reach and nobody can hear.
    pub fn sweep(&mut self) {
        loop {
            let is_gone = |place: usize, n: &Node| {
                // What it gives to itself counts neither way.
                let is_fed = n.inputs.iter().flatten().any(|w| w.0 != place);
                let is_taken = n.targets.iter().any(|t| *t != place);
                // One that has begun, or will, tells script when it is over.
                let plays = n.is_source() && match &n.kind {
                    Kind::Player(p) => p.times.start.is_some(),
                    Kind::Oscillator(o) => o.times.start.is_some(),
                    Kind::Constant(times) => times.start.is_some(),
                    _ => false,
                };
                let rests = n.quiet.saturating_mul(BLOCK) > n.kind.tail(self.rate);
                n.is_lost && !plays && (!is_taken || (!is_fed && rests && !matches!(n.kind, Kind::Media(_) | Kind::Shaper(_) | Kind::Worklet(_))))
            };
            let gone: Vec<usize> = self.nodes.iter().enumerate().filter(|(i, n)| n.as_deref().is_some_and(|n| is_gone(*i, n))).map(|(i, _)| i).collect();
            if gone.is_empty() {
                return;
            }
            gone.into_iter().for_each(|place| self.remove(place));
        }
    }

    /// Finds an order in which each comes after what it takes from.
    fn sort(&mut self) {
        self.is_changed = false;
        self.order.clear();
        let mut waits = vec![0_usize; self.nodes.len()];
        let mut ready = Vec::new();
        let mut left = 0;
        for (i, node) in self.nodes.iter_mut().enumerate() {
            let Some(node) = node else { continue };
            (node.is_early, node.is_mute) = (false, false);
            waits[i] = node.wires().count();
            left += 1;
            if waits[i] == 0 {
                ready.push(i);
            }
        }
        let mut is_done = vec![false; self.nodes.len()];
        let (mut any, mut seen) = (0, HashMap::new());
        while left > 0 {
            while let Some(place) = ready.pop() {
                if std::mem::replace(&mut is_done[place], true) {
                    continue;
                }
                left -= 1;
                self.order.push(place);
                let Some(node) = &self.nodes[place] else { continue };
                for &target in &node.targets {
                    waits[target] = waits[target].saturating_sub(1);
                    if waits[target] == 0 && !is_done[target] {
                        ready.push(target);
                    }
                }
            }
            if left == 0 {
                break;
            }
            // Only loops are left, and what comes after them. Who goes back from one to what it
            // waits for comes round some time.
            while any < is_done.len() && (is_done[any] || self.nodes[any].is_none()) {
                any += 1;
            }
            if any >= is_done.len() {
                break;
            }
            let mut way = vec![any];
            seen.clear();
            seen.insert(any, 0);
            let from = loop {
                let last = way.last().copied().unwrap_or(any);
                let next = self.nodes[last].as_ref().and_then(|n| n.wires().map(|w| w.0).find(|p| !is_done[*p]));
                let Some(next) = next else { break way.len() - 1 };
                if let Some(at) = seen.insert(next, way.len()) {
                    break at;
                }
                way.push(next);
            };
            let round = &way[from..];
            let delay = round.iter().copied().find(|p| matches!(self.nodes[*p].as_ref().map(|n| &n.kind), Some(Kind::Delay(_))));
            for &place in delay.as_slice().iter().chain(round.iter().filter(|_| delay.is_none())) {
                if let Some(node) = &mut self.nodes[place] {
                    (node.is_early, node.is_mute) = (delay.is_some(), delay.is_none());
                }
                ready.push(place);
            }
        }
    }

    /// The samples that come to an input.
    fn gather(&self, wires: &[(usize, u32)], mixing: Mixing, into: &mut Bus) {
        let outs = || wires.iter().filter_map(|&(place, out)| self.nodes.get(place)?.as_ref()?.outs.get(out as usize));
        let most = outs().filter(|o| !o.is_silent).map(|o| o.channels.len()).max().unwrap_or(1);
        into.clear(match mixing.mode {
            0 => most,
            1 => most.min(mixing.count),
            _ => mixing.count,
        });
        outs().for_each(|out| into.add(out, mixing.is_discrete));
    }

    fn listener(&mut self, t: f64) -> Listener {
        let mut all = [[0.0; 3], [0.0, 0.0, -1.0], [0.0, 1.0, 0.0]];
        let frame = 1.0 / self.rate;
        let place = self.nodes.iter().position(|n| n.as_ref().is_some_and(|n| matches!(n.kind, Kind::Listener)));
        if let Some(node) = place.and_then(|i| self.nodes[i].as_mut()) {
            for (i, param) in node.params.iter_mut().enumerate().take(9) {
                param.run(t, frame, None);
                all[i / 3][i % 3] = f64::from(param.first());
            }
        }
        all
    }

    /// Computes the next block, which is there until the one after it: the channels of the
    /// destination.
    pub fn run(&mut self) -> &[Block] {
        if self.is_changed {
            self.sort();
        }
        if self.lost && self.frame.is_multiple_of(BLOCK as u64 * 64) {
            self.sweep();
            if self.is_changed {
                self.sort();
            }
            self.lost = self.nodes.iter().flatten().any(|n| n.is_lost);
        }
        let (t, frame) = (self.now(), 1.0 / self.rate);
        let has_panner = self.nodes.iter().flatten().any(|n| matches!(n.kind, Kind::Panner(..)));
        let listener = if has_panner { self.listener(t) } else { Listener::default() };
        let held = self.held.clone();
        let moment = Moment { t, frame, listener: &listener, held: &held };
        let order = std::mem::take(&mut self.order);
        let mut deadline = None;
        let mut inputs: Vec<Bus> = Vec::new();
        let mut added = Bus::default();
        let one = Mixing { count: 1, mode: 2, is_discrete: false };
        let (mut over, mut early) = (Vec::new(), Vec::new());
        let mut is_quiet = true;
        for &place in &order {
            let Some(mut node) = self.nodes[place].take() else { continue };
            for param in &mut node.params {
                if param.inputs.is_empty() {
                    param.run(t, frame, None);
                } else {
                    let wires = std::mem::take(&mut param.inputs);
                    self.gather(&wires, one, &mut added);
                    param.inputs = wires;
                    param.run(t, frame, Some(&added.channels[0]));
                }
            }
            if node.is_mute {
                node.outs.iter_mut().for_each(|o| o.clear(1));
                node.quiet = node.quiet.saturating_add(1);
            } else if let (true, Node { kind: Kind::Delay(delay), params, outs, .. }) = (node.is_early, &mut *node) {
                delay.give(&params[0], self.rate, &mut outs[0], &held);
                early.push(place);
            } else {
                inputs.resize_with(node.inputs.len(), Bus::default);
                for (wires, input) in node.inputs.iter().zip(&mut inputs) {
                    if wires.is_empty() && matches!(node.kind, Kind::Worklet(_)) {
                        input.channels.clear();
                        input.is_silent = true;
                    } else {
                        self.gather(wires, node.mixing, input);
                    }
                }
                let is_silent = inputs.iter().all(|i| i.is_silent);
                node.quiet = if is_silent { node.quiet.saturating_add(1) } else { 0 };
                if let Kind::Worklet(p) = &mut node.kind {
                    if !self.worklet_failed {
                        self.worklet_failed = !p.run(self.frame, &inputs, &node.params, &mut node.outs, &held, &mut deadline, self.rate);
                    }
                } else if node.kind.run(&node.params, &inputs, &mut node.outs, &moment) {
                    over.push(place);
                }
                is_quiet &= node.outs.iter().all(|o| o.is_silent || !node.is_source());
            }
            is_quiet &= node.id != 0 || node.outs[0].is_silent;
            self.nodes[place] = Some(node);
        }
        for place in early {
            let Some(mut node) = self.nodes[place].take() else { continue };
            // It is not there itself: a delay that feeds itself has its output here.
            let own = node.outs.clone();
            let mut input = Bus::default();
            self.gather(&node.inputs[0], node.mixing, &mut input);
            if node.inputs[0].iter().any(|w| w.0 == place) {
                if input.is_silent {
                    input.clear(own[0].channels.len());
                }
                input.add(&own[0], node.mixing.is_discrete);
            }
            node.quiet = if input.is_silent { node.quiet.saturating_add(1) } else { 0 };
            if let Kind::Delay(delay) = &mut node.kind {
                delay.take(&input, &held);
            }
            self.nodes[place] = Some(node);
        }
        self.order = order;
        for place in over {
            if let Some(node) = &self.nodes[place] {
                self.ended.push(node.id);
            }
            self.remove(place);
        }
        self.quiet = if is_quiet { self.quiet.saturating_add(1) } else { 0 };
        self.frame += BLOCK as u64;
        let place = self.places.get(&0).copied();
        match place.and_then(|i| self.nodes[i].as_ref()) {
            Some(node) => &node.outs[0].channels,
            None => &[],
        }
    }

    /// How long nothing will happen, in seconds: `None` if something is to be heard now,
    /// and without end if nothing is planned at all.
    pub fn rests(&self) -> Option<f64> {
        let now = self.now();
        let mut next = f64::INFINITY;
        let mut tail = 0;
        for node in self.nodes.iter().flatten() {
            let times = match &node.kind {
                Kind::Player(p) => p.times,
                Kind::Oscillator(o) => o.times,
                Kind::Constant(times) => *times,
                Kind::Worklet(p) if !p.stopped => return None,
                Kind::Stream(stream) if stream.wanted() => return None,
                Kind::Media(taps) if taps.iter().any(|t| t.plays()) => return None,
                _ => {
                    tail = tail.max(node.kind.tail(self.rate));
                    continue;
                }
            };
            if let Some(start) = times.start {
                next = next.min(start - now);
            }
        }
        let is_over = self.quiet.saturating_mul(BLOCK) > tail + self.rate as usize;
        (is_over && next > 0.0).then_some(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: f64 = 44_100.0;

    struct Bench(Engine);

    impl Bench {
        fn new() -> Bench {
            let mut engine = Engine::new(RATE, Arc::default());
            engine.obey(Order::Node { id: 0, kind: kind::DESTINATION, extra: Extra { outputs: 2, ..Extra::default() }, params: Vec::new() });
            Bench(engine)
        }

        fn node(&mut self, id: u32, kind: u32, extra: Extra) {
            let params = ranges(kind, RATE as f32).iter().map(|r| Arc::new(Shown::new(r.0))).collect();
            self.0.obey(Order::Node { id, kind, extra, params });
        }

        fn wire(&mut self, from: u32, to: u32) {
            self.0.obey(Order::Connect { from, output: 0, to, port: Port::Input(0) });
        }

        fn set(&mut self, node: u32, param: u32, value: f32) {
            self.0.obey(Order::Param { node, param, change: Change::Value(value, 0) });
        }

        fn start(&mut self, node: u32, at: f64) {
            self.0.obey(Order::Start { node, at, offset: 0.0, length: None });
        }

        fn samples(&mut self, node: u32, channels: Vec<Vec<f32>>, rate: f32) {
            let held = Held::take(&self.0.held, 1).unwrap();
            self.0.obey(Order::Samples(node, Some(Arc::new(Pcm { rate, channels, held }))));
        }

        fn run(&mut self, blocks: usize) -> [Vec<f32>; 2] {
            let mut out = [Vec::new(), Vec::new()];
            for _ in 0..blocks {
                let block = self.0.run();
                out[0].extend_from_slice(&block[0]);
                out[1].extend_from_slice(&block[1]);
            }
            out
        }
    }

    #[test]
    fn recorder_destination_hears_the_graph_without_the_speaker() {
        use lean_sys::capture::Caught;
        #[derive(Default)]
        struct Samples(Mutex<Vec<f32>>);
        impl crate::TrackFeed for Samples {
            fn wanted(&self) -> bool {
                true
            }
            fn send(&self, piece: Caught) {
                if let Caught::Sound(samples) = piece {
                    self.0.lock().unwrap().extend_from_slice(&samples);
                }
            }
        }
        let feed = Arc::<Samples>::default();
        let mut b = Bench::new();
        b.node(2, kind::CONSTANT, Extra::default());
        b.node(3, kind::DESTINATION, Extra::default());
        b.0.obey(Order::Stream(3, feed.clone()));
        b.wire(2, 3);
        b.set(2, 0, 0.5);
        b.start(2, 0.);
        assert!(b.run(10)[0].iter().all(|v| *v == 0.));
        let sent = feed.0.lock().unwrap();
        assert_eq!(sent.len(), (10 * BLOCK * 48000) / 44100);
        assert!(sent.iter().skip(2).all(|v| *v == 0.5));
    }

    #[test]
    fn a_buffer_plays_and_is_over() {
        let mut b = Bench::new();
        b.node(2, kind::PLAYER, Extra::default());
        b.node(3, kind::GAIN, Extra::default());
        b.set(3, 0, 0.5);
        b.samples(2, vec![(0..200).map(|i| i as f32).collect()], RATE as f32);
        b.wire(2, 3);
        b.wire(3, 0);
        b.start(2, 10.0 / RATE);
        let out = b.run(3);
        assert_eq!((out[0][10], out[0][11], out[0][209], out[1][209], out[0][210]), (0.0, 0.5, 99.5, 99.5, 0.0));
        assert_eq!(b.0.ended, [2]);
        assert_eq!(b.0.places.len(), 2);
        assert_eq!(b.0.wires, 1);
        // One of half the rate, that loops.
        b.node(4, kind::PLAYER, Extra::default());
        b.samples(4, vec![vec![0.0, 2.0, 4.0]], RATE as f32 / 2.0);
        b.0.obey(Order::Loop(4, true, 0.0, 0.0));
        b.wire(4, 0);
        b.start(4, 0.0);
        assert_eq!(b.run(1)[0][..8], [0.0, 1.0, 2.0, 3.0, 4.0, 2.0, 0.0, 1.0]);
    }

    #[test]
    fn a_wave_goes_through_filters() {
        let level = |frequency: f32, kind: u32| {
            let mut b = Bench::new();
            b.node(2, kind::OSCILLATOR, Extra::default());
            b.set(2, 0, frequency);
            b.node(3, kind::BIQUAD, Extra::default());
            b.0.obey(Order::Type(3, kind));
            b.set(3, 0, 1000.0);
            b.wire(2, 3);
            b.wire(3, 0);
            b.start(2, 0.0);
            b.run(100)[0][6400..].iter().fold(0.0_f32, |a, v| a.max(v.abs()))
        };
        assert!(level(100.0, 0) > 0.95 && level(10_000.0, 0) < 0.05);
        assert!(level(100.0, 1) < 0.05 && level(10_000.0, 1) > 0.95);
        // This one goes through as it is.
        assert!((level(10_000.0, 7) - 1.0).abs() < 0.05);
    }

    #[test]
    fn a_loop_needs_a_delay() {
        let mut b = Bench::new();
        b.node(2, kind::PLAYER, Extra::default());
        b.samples(2, vec![vec![1.0]], RATE as f32);
        b.node(3, kind::DELAY, Extra { most: 1.0, ..Extra::default() });
        b.set(3, 0, 1000.0 / RATE as f32);
        b.node(4, kind::GAIN, Extra::default());
        b.set(4, 0, 0.5);
        for (from, to) in [(2, 3), (3, 4), (4, 3), (3, 0)] {
            b.wire(from, to);
        }
        b.start(2, 0.0);
        let out = b.run(30);
        for (i, v) in out[0].iter().enumerate() {
            let right = match i { 1000 => 1.0, 2000 => 0.5, 3000 => 0.25, _ => 0.0 };
            assert!((v - right).abs() < 0.01, "{i} {v}");
        }
        // Without one, nothing is heard, and nothing hangs.
        b.node(5, kind::GAIN, Extra::default());
        b.wire(5, 5);
        b.wire(5, 0);
        b.node(6, kind::CONSTANT, Extra::default());
        b.wire(6, 0);
        b.start(6, 0.0);
        assert_eq!(b.run(20)[0][2000], 1.0);
    }

    #[test]
    fn a_parameter_follows_a_node() {
        let mut b = Bench::new();
        b.node(2, kind::CONSTANT, Extra::default());
        b.node(3, kind::CONSTANT, Extra::default());
        b.set(3, 0, 2.0);
        b.node(4, kind::STEREO, Extra::default());
        b.set(4, 0, 1.0);
        b.0.obey(Order::Connect { from: 2, output: 0, to: 3, port: Port::Param(0) });
        b.wire(3, 4);
        b.wire(4, 0);
        b.start(2, 0.0);
        b.start(3, 0.0);
        let out = b.run(1);
        assert!(out[0][5].abs() < 1e-6 && (out[1][5] - 3.0).abs() < 1e-6);
        b.0.obey(Order::Disconnect { from: 2, output: None, to: Some((3, Some(Port::Param(0)))) });
        assert!((b.run(1)[1][5] - 2.0).abs() < 1e-6);
        assert_eq!(b.0.wires, 2);
    }

    #[test]
    fn what_nobody_hears_is_let_go() {
        let mut b = Bench::new();
        for i in 1..=100 {
            b.node(2 * i, kind::PLAYER, Extra::default());
            b.samples(2 * i, vec![vec![1.0; 100]], RATE as f32);
            b.node(2 * i + 1, kind::GAIN, Extra::default());
            b.wire(2 * i, 2 * i + 1);
            b.wire(2 * i + 1, 0);
            b.start(2 * i, 0.0);
        }
        b.0.obey(Order::Lost((2..=201).collect()));
        assert!(b.0.rests().is_none());
        let out = b.run(1);
        assert_eq!(out[0][50], 100.0);
        assert_eq!(b.0.rests(), None);
        b.run(130);
        assert_eq!((b.0.places.len(), b.0.wires), (1, 0));
        b.run(300);
        assert_eq!(b.0.rests(), Some(f64::INFINITY));
        b.node(500, kind::OSCILLATOR, Extra::default());
        b.start(500, 1000.0);
        assert!(b.0.rests().is_some_and(|t| t > 900.0 && t < 1000.0));
    }

    #[test]
    fn what_is_lost_before_it_runs_is_let_go() {
        let mut b = Bench::new();
        let room = b.0.held.clone();
        for i in 1..=100 {
            let extra = |params| Extra { room: Held::node(&room, params, 1), ..Extra::default() };
            b.node(2 * i, kind::OSCILLATOR, extra(2));
            b.node(2 * i + 1, kind::GAIN, extra(1));
            b.wire(2 * i, 2 * i + 1);
            b.wire(2 * i + 1, 0);
            b.0.obey(Order::Curve(2 * i, Curve::take(&room, vec![0.0; 1000])));
        }
        b.start(2, 0.0);
        assert_eq!(room.load(std::sync::atomic::Ordering::Relaxed), 100 * 7 * 1024);
        b.0.obey(Order::Lost((2..=201).collect()));
        b.0.sweep();
        // One will be heard.
        assert_eq!((b.0.places.len(), b.0.wires), (3, 2));
        assert_eq!(room.load(std::sync::atomic::Ordering::Relaxed), 7 * 1024);
    }

    #[test]
    fn what_feeds_itself_is_let_go() {
        let mut b = Bench::new();
        for (id, kind) in [(2, kind::DELAY), (3, kind::GAIN)] {
            b.node(id, kind, Extra { most: 1.0, ..Extra::default() });
            b.wire(id, id);
            b.0.obey(Order::Connect { from: id, output: 0, to: id, port: Port::Param(0) });
        }
        b.wire(2, 3);
        assert_eq!(b.0.wires, 5);
        for id in [3, 2] {
            let place = b.0.places[&id];
            b.0.remove(place);
        }
        assert_eq!((b.0.places.len(), b.0.wires), (1, 0));
        // One that is lost goes by itself, and there is room for others.
        b.node(4, kind::GAIN, Extra::default());
        b.wire(4, 4);
        b.wire(4, 0);
        b.0.obey(Order::Lost(vec![4]));
        b.run(65);
        assert_eq!((b.0.places.len(), b.0.wires), (1, 0));
        b.node(5, kind::GAIN, Extra::default());
        b.wire(5, 0);
        assert_eq!(b.0.nodes.iter().flatten().filter(|n| n.id == 0).map(|n| n.inputs[0].len()).sum::<usize>(), 1);
    }

    #[test]
    fn places_are_heard() {
        let mut b = Bench::new();
        b.node(1, kind::LISTENER, Extra::default());
        b.node(2, kind::CONSTANT, Extra::default());
        b.node(3, kind::PANNER, Extra::default());
        b.set(3, 0, 10.0);
        b.wire(2, 3);
        b.wire(3, 0);
        b.start(2, 0.0);
        let out = b.run(2);
        assert!(out[0][200].abs() < 1e-3 && (out[1][200] - 0.1).abs() < 1e-3, "{} {}", out[0][200], out[1][200]);
    }

    #[test]
    fn what_is_loud_becomes_less_so() {
        let mut b = Bench::new();
        b.node(2, kind::CONSTANT, Extra::default());
        let reduction = Arc::<std::sync::atomic::AtomicU32>::default();
        b.node(3, kind::COMPRESSOR, Extra { reduction: Some(reduction.clone()), ..Extra::default() });
        b.wire(2, 3);
        b.wire(3, 0);
        b.start(2, 0.0);
        let out = b.run(100);
        let down = f32::from_bits(reduction.load(std::sync::atomic::Ordering::Relaxed));
        assert!(down < -5.0 && down > -30.0, "{down}");
        assert!(out[0][12_000] > 0.2 && out[0][12_000] < 1.0, "{}", out[0][12_000]);
    }
}
