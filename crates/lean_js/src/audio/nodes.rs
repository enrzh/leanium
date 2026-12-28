//! What each kind of `AudioNode` does with a block of samples.

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use super::fft::{Response, Room, Wave};
use super::param::{Block, Param, BLOCK};
use super::AudioTap;

pub(crate) const SILENCE: Block = [0.0; BLOCK];

// ----- memory -----

/// Bytes that all contexts of a page, with its frames, may hold for buffers and delays, and for
/// what offline ones compute.
pub(crate) const MAX_HELD: usize = 512 << 20;
/// Beyond that there is room for small things: nodes, orders and changes of parameters. So they
/// go on when no more sound fits.
const MAX_SMALL: usize = 256 << 20;
/// What an order on its way or a planned change counts.
const SMALL: usize = 256;

/// What is taken of that until it is dropped.
#[derive(Debug)]
pub(crate) struct Held(Arc<AtomicUsize>, usize);

impl Held {
    pub fn take(all: &Arc<AtomicUsize>, bytes: usize) -> Option<Held> {
        Held::up_to(MAX_HELD, all, bytes)
    }

    /// For an order or a change.
    pub fn small(all: &Arc<AtomicUsize>) -> Option<Held> {
        Held::up_to(MAX_HELD + MAX_SMALL, all, SMALL)
    }

    /// For a node with so many parameters and outputs.
    pub fn node(all: &Arc<AtomicUsize>, params: usize, outputs: usize) -> Option<Held> {
        Held::up_to(MAX_HELD + MAX_SMALL, all, 1024 * (1 + params + outputs))
    }

    fn up_to(most: usize, all: &Arc<AtomicUsize>, bytes: usize) -> Option<Held> {
        let more = |held: usize| held.checked_add(bytes).filter(|sum| *sum <= most);
        all.try_update(Ordering::Relaxed, Ordering::Relaxed, more).ok()?;
        Some(Held(all.clone(), bytes))
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.0.fetch_sub(self.1, Ordering::Relaxed);
    }
}

/// A list of numbers that script has given, counted for as long as it is somewhere.
#[derive(Debug)]
pub(crate) struct Curve {
    values: Vec<f32>,
    _held: Held,
}

impl Curve {
    pub fn take(all: &Arc<AtomicUsize>, values: Vec<f32>) -> Option<Arc<Curve>> {
        let held = Held::take(all, values.len() * 4)?;
        Some(Arc::new(Curve { values, _held: held }))
    }
}

impl std::ops::Deref for Curve {
    type Target = [f32];

    fn deref(&self) -> &[f32] {
        &self.values
    }
}

/// The samples of an `AudioBuffer`.
#[derive(Debug)]
pub(crate) struct Pcm {
    pub rate: f32,
    /// Of one length.
    pub channels: Vec<Vec<f32>>,
    pub held: Held,
}

impl Pcm {
    fn frames(&self) -> usize {
        self.channels.first().map_or(0, Vec::len)
    }
}

// ----- several channels -----

/// The samples of an output or an input: at least one channel.
#[derive(Clone, Debug)]
pub(crate) struct Bus {
    pub channels: Vec<Block>,
    pub is_silent: bool,
}

impl Default for Bus {
    fn default() -> Bus {
        Bus { channels: vec![SILENCE], is_silent: true }
    }
}

/// Which channel goes where, and how loud, for speakers: 1, 2, 4 and 5.1 channels.
fn ways(from: usize, to: usize) -> Option<&'static [(usize, usize, f32)]> {
    const HALF: f32 = std::f32::consts::FRAC_1_SQRT_2;
    Some(match (from, to) {
        (1, 2 | 4) => &[(0, 0, 1.0), (0, 1, 1.0)],
        (1, 6) => &[(0, 2, 1.0)],
        (2, 4 | 6) => &[(0, 0, 1.0), (1, 1, 1.0)],
        (4, 6) => &[(0, 0, 1.0), (1, 1, 1.0), (2, 4, 1.0), (3, 5, 1.0)],
        (2, 1) => &[(0, 0, 0.5), (1, 0, 0.5)],
        (4, 1) => &[(0, 0, 0.25), (1, 0, 0.25), (2, 0, 0.25), (3, 0, 0.25)],
        (6, 1) => &[(0, 0, HALF), (1, 0, HALF), (2, 0, 1.0), (4, 0, 0.5), (5, 0, 0.5)],
        (4, 2) => &[(0, 0, 0.5), (2, 0, 0.5), (1, 1, 0.5), (3, 1, 0.5)],
        (6, 2) => &[(0, 0, 1.0), (2, 0, HALF), (4, 0, HALF), (1, 1, 1.0), (2, 1, HALF), (5, 1, HALF)],
        (6, 4) => &[(0, 0, 1.0), (2, 0, HALF), (1, 1, 1.0), (2, 1, HALF), (4, 2, 1.0), (5, 3, 1.0)],
        _ => return None,
    })
}

impl Bus {
    pub fn clear(&mut self, channels: usize) {
        self.channels.clear();
        self.channels.resize(channels.max(1), SILENCE);
        self.is_silent = true;
    }

    /// Adds samples to those that are there, with as many channels as there are.
    pub fn add(&mut self, from: &Bus, is_discrete: bool) {
        if from.is_silent {
            return;
        }
        self.is_silent = false;
        let (n, m) = (from.channels.len(), self.channels.len());
        let mut put = |i: usize, to: usize, factor: f32| {
            if let (Some(from), Some(to)) = (from.channels.get(i), self.channels.get_mut(to)) {
                to.iter_mut().zip(from).for_each(|(to, from)| *to += from * factor);
            }
        };
        match ways(n, m).filter(|_| !is_discrete) {
            Some(ways) => ways.iter().for_each(|&(i, to, factor)| put(i, to, factor)),
            None => (0..n.min(m)).for_each(|i| put(i, i, 1.0)),
        }
    }
}

// ----- sources -----

/// When a source plays.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Times {
    pub start: Option<f64>,
    pub stop: Option<f64>,
}

impl Times {
    /// The part of the block in which it plays, if any, and whether it is over after that.
    fn part(&self, t: f64, frame: f64) -> (usize, usize, bool) {
        let Some(start) = self.start else { return (0, 0, false) };
        let place = |at: f64| (((at - t) / frame) - 1e-6).ceil().clamp(0.0, BLOCK as f64) as usize;
        let stop = self.stop.unwrap_or(f64::INFINITY);
        (place(start), place(stop), stop <= t + frame * BLOCK as f64)
    }
}

#[derive(Debug, Default)]
pub(crate) struct Player {
    pub pcm: Option<Arc<Pcm>>,
    pub times: Times,
    pub loops: bool,
    pub ends: (f64, f64),
    /// Where it begins, and what it plays at most, in seconds of the buffer.
    pub offset: f64,
    pub length: Option<f64>,
    /// In frames of the buffer.
    place: Option<f64>,
    played: f64,
}

impl Player {
    fn run(&mut self, params: &[Param], out: &mut Bus, t: f64, frame: f64) -> bool {
        let (from, to, mut over) = self.times.part(t, frame);
        let Some(pcm) = &self.pcm else {
            out.clear(1);
            return over;
        };
        out.clear(pcm.channels.len());
        if from >= to {
            return over;
        }
        let rate = f64::from(pcm.rate);
        let step = rate * frame * f64::from(params[0].first()) * (f64::from(params[1].first()) / 1200.0).exp2();
        let step = if step.is_finite() { step } else { 0.0 };
        let frames = pcm.frames();
        let end = frames as f64;
        // Where it goes round.
        let (first, last) = match self.ends {
            (a, b) if b > a && a >= 0.0 && a * rate < end => (a * rate, (b * rate).min(end)),
            _ => (0.0, end),
        };
        let mut place = self.place.unwrap_or_else(|| {
            let start = (self.offset * rate).clamp(0.0, end);
            // A start between two samples of the output.
            let late = t + frame * from as f64 - self.times.start.unwrap_or(t);
            if self.loops && start >= last { first } else { start + late.clamp(0.0, frame) / frame * step }
        });
        let most = self.length.map_or(f64::INFINITY, |l| l * rate);
        out.is_silent = false;
        for i in from..to {
            if self.loops {
                if last > first && (place >= last || (place < first && step < 0.0)) {
                    place = first + (place - first).rem_euclid(last - first);
                }
            } else if place >= end || place < 0.0 {
                over = true;
            }
            if over && (place >= end || place < 0.0) || self.played >= most || frames == 0 {
                over = true;
                break;
            }
            let at = place as usize;
            let part = (place - at as f64) as f32;
            let next = if self.loops && (at + 1) as f64 >= last { first as usize } else { at + 1 };
            for (channel, out) in pcm.channels.iter().zip(&mut out.channels) {
                let a = channel.get(at).copied().unwrap_or(0.0);
                out[i] = if part == 0.0 { a } else { a + (channel.get(next).copied().unwrap_or(0.0) - a) * part };
            }
            place += step;
            self.played += step.abs();
        }
        self.place = Some(place);
        over
    }
}

#[derive(Debug, Default)]
pub(crate) struct Oscillator {
    /// `None` for a sine.
    pub wave: Option<Arc<Wave>>,
    pub times: Times,
    phase: f64,
}

impl Oscillator {
    fn run(&mut self, params: &[Param], out: &mut Bus, t: f64, frame: f64) -> bool {
        let (from, to, over) = self.times.part(t, frame);
        out.clear(1);
        if from >= to {
            return over;
        }
        out.is_silent = false;
        let is_constant = params[0].is_constant && params[1].is_constant;
        let step = |i: usize| {
            let (frequency, detune) = (f64::from(params[0].values[i]), f64::from(params[1].values[i]));
            let step = frequency * if detune == 0.0 { 1.0 } else { (detune / 1200.0).exp2() } * frame;
            if step.is_finite() { step } else { 0.0 }
        };
        let mut now = step(0);
        for (i, out) in out.channels[0].iter_mut().enumerate().take(to).skip(from) {
            if !is_constant {
                now = step(i);
            }
            *out = match &self.wave {
                None if now.abs() < 0.5 => (self.phase * std::f64::consts::TAU).sin() as f32,
                None => 0.0,
                Some(wave) => wave.at(self.phase, now),
            };
            self.phase = (self.phase + now).rem_euclid(1.0);
        }
        over
    }
}

// ----- filters -----

/// b0, b1, b2, a1, a2, with a0 = 1.
pub(crate) type Factors = [f64; 5];

/// Those of a `BiquadFilterNode`. `frequency` is a part of the sample rate.
pub(crate) fn biquad(kind: u32, frequency: f64, q: f64, gain: f64) -> Factors {
    let frequency = frequency.clamp(0.0, 0.5);
    let w = std::f64::consts::TAU * frequency;
    let (sin, cos) = w.sin_cos();
    let a = 10_f64.powf(gain / 40.0);
    let root = a.sqrt();
    let alpha = match kind {
        // For these, it is in decibels.
        0 | 1 => sin / (2.0 * 10_f64.powf(q / 20.0)),
        3 | 4 => sin / 2.0 * 2_f64.sqrt(),
        _ => sin / (2.0 * q.max(1e-6)),
    };
    let [b0, b1, b2, a0, a1, a2] = match kind {
        0 => [(1.0 - cos) / 2.0, 1.0 - cos, (1.0 - cos) / 2.0, 1.0 + alpha, -2.0 * cos, 1.0 - alpha],
        1 => [(1.0 + cos) / 2.0, -1.0 - cos, (1.0 + cos) / 2.0, 1.0 + alpha, -2.0 * cos, 1.0 - alpha],
        2 => [alpha, 0.0, -alpha, 1.0 + alpha, -2.0 * cos, 1.0 - alpha],
        3 => [
            a * ((a + 1.0) - (a - 1.0) * cos + 2.0 * alpha * root),
            2.0 * a * ((a - 1.0) - (a + 1.0) * cos),
            a * ((a + 1.0) - (a - 1.0) * cos - 2.0 * alpha * root),
            (a + 1.0) + (a - 1.0) * cos + 2.0 * alpha * root,
            -2.0 * ((a - 1.0) + (a + 1.0) * cos),
            (a + 1.0) + (a - 1.0) * cos - 2.0 * alpha * root,
        ],
        4 => [
            a * ((a + 1.0) + (a - 1.0) * cos + 2.0 * alpha * root),
            -2.0 * a * ((a - 1.0) + (a + 1.0) * cos),
            a * ((a + 1.0) + (a - 1.0) * cos - 2.0 * alpha * root),
            (a + 1.0) - (a - 1.0) * cos + 2.0 * alpha * root,
            2.0 * ((a - 1.0) - (a + 1.0) * cos),
            (a + 1.0) - (a - 1.0) * cos - 2.0 * alpha * root,
        ],
        5 => [1.0 + alpha * a, -2.0 * cos, 1.0 - alpha * a, 1.0 + alpha / a, -2.0 * cos, 1.0 - alpha / a],
        6 => [1.0, -2.0 * cos, 1.0, 1.0 + alpha, -2.0 * cos, 1.0 - alpha],
        _ => [1.0 - alpha, -2.0 * cos, 1.0 + alpha, 1.0 + alpha, -2.0 * cos, 1.0 - alpha],
    };
    let all = [b0 / a0, b1 / a0, b2 / a0, a1 / a0, a2 / a0];
    if all.iter().all(|v| v.is_finite()) { all } else { [1.0, 0.0, 0.0, 0.0, 0.0] }
}

/// A filter of any order, with what it remembers of each channel.
#[derive(Debug, Default)]
pub(crate) struct Filter {
    /// The kind, for one with parameters.
    pub kind: u32,
    /// For the others.
    forward: Vec<f64>,
    back: Vec<f64>,
    past: Vec<Vec<f64>>,
}

impl Filter {
    /// Of these factors.
    pub fn of(forward: Vec<f64>, back: Vec<f64>) -> Filter {
        Filter { kind: 0, forward, back, past: Vec::new() }
    }

    fn run(&mut self, params: &[Param], input: &Bus, out: &mut Bus, frame: f64) {
        let is_quiet = |past: &Vec<Vec<f64>>| past.iter().flatten().all(|v| v.abs() < 1e-9);
        let count = if input.is_silent { self.past.len().max(1) } else { input.channels.len() };
        out.clear(count);
        if input.is_silent && is_quiet(&self.past) {
            self.past.clear();
            return;
        }
        out.is_silent = false;
        let order = if params.is_empty() { self.forward.len().max(self.back.len()) } else { 3 };
        self.past.resize_with(count, Vec::new);
        self.past.iter_mut().for_each(|p| p.resize(order, 0.0));
        let is_constant = params.iter().all(|p| p.is_constant);
        let factors = |i: usize| {
            let [frequency, detune, q, gain] = [0, 1, 2, 3].map(|p| f64::from(params[p].values[i]));
            biquad(self.kind, frequency * (detune / 1200.0).exp2() * frame, q, gain)
        };
        let mut f = if params.is_empty() { Factors::default() } else { factors(0) };
        for i in 0..BLOCK {
            if !params.is_empty() && !is_constant {
                f = factors(i);
            }
            for (c, (out, past)) in out.channels.iter_mut().zip(&mut self.past).enumerate() {
                let x = input.channels.get(c).map_or(0.0, |b| f64::from(b[i]));
                let y;
                if params.is_empty() {
                    let get = |list: &[f64], i: usize| list.get(i).copied().unwrap_or(0.0);
                    y = get(&self.forward, 0) * x + past[0];
                    for k in 1..order {
                        past[k - 1] = get(&self.forward, k) * x - get(&self.back, k) * y + get(past, k);
                    }
                } else {
                    y = f[0] * x + past[0];
                    past[0] = f[1] * x - f[3] * y + past[1];
                    past[1] = f[2] * x - f[4] * y;
                }
                if !y.is_finite() {
                    past.fill(0.0);
                }
                out[i] = if y.is_finite() { y as f32 } else { 0.0 };
            }
        }
    }
}

// ----- what goes by later -----

#[derive(Debug, Default)]
pub(crate) struct Delay {
    /// Longest, in seconds.
    most: f64,
    channels: Vec<Vec<f32>>,
    /// Where the block begins.
    at: usize,
    held: Vec<Held>,
    /// Blocks since something came in.
    quiet: usize,
}

impl Delay {
    pub fn new(most: f64) -> Delay {
        Delay { most, ..Delay::default() }
    }

    fn len(&self) -> usize {
        self.channels.first().map_or(0, Vec::len)
    }

    /// Makes room for this many frames of the past.
    fn grow(&mut self, frames: usize, all: &Arc<AtomicUsize>) {
        let old = self.len();
        if frames + 2 * BLOCK <= old {
            return;
        }
        let new = (frames + 2 * BLOCK).next_power_of_two();
        let count = self.channels.len().max(1);
        let Some(held) = Held::take(all, (new - old).saturating_mul(4 * count)) else { return };
        self.held.push(held);
        self.channels.resize_with(count, Vec::new);
        for channel in &mut self.channels {
            channel.rotate_left(self.at.min(old));
            // The newest are at the end.
            let mut longer = vec![0.0; new - old];
            longer.append(channel);
            *channel = longer;
        }
        self.at = 0;
    }

    fn widen(&mut self, count: usize, all: &Arc<AtomicUsize>) {
        while self.channels.len() < count {
            let len = self.len();
            let Some(held) = Held::take(all, len * 4) else { return };
            self.held.push(held);
            // What was one channel goes on in both.
            let new = self.channels.first().filter(|_| self.channels.len() == 1).cloned();
            self.channels.push(new.unwrap_or_else(|| vec![0.0; len]));
        }
    }

    fn write(&mut self, input: &Bus) {
        let len = self.len();
        for (c, channel) in self.channels.iter_mut().enumerate() {
            let from = input.channels.get(c).or(input.channels.first()).unwrap_or(&SILENCE);
            for (i, v) in from.iter().enumerate() {
                channel[(self.at + i) % len] = *v;
            }
        }
    }

    fn read(&self, time: &Param, least: f64, rate: f64, out: &mut Bus) {
        let len = self.len();
        out.clear(self.channels.len());
        if len == 0 || self.quiet.saturating_mul(BLOCK) > len {
            return;
        }
        out.is_silent = false;
        for i in 0..BLOCK {
            let back = (f64::from(time.values[i]) * rate).clamp(least, (len - 2 * BLOCK) as f64);
            let place = (self.at + i + len) as f64 - back;
            let whole = place.floor();
            let (a, part) = (whole as usize, (place - whole) as f32);
            for (channel, out) in self.channels.iter().zip(&mut out.channels) {
                let (v, next) = (channel[a % len], if part > 0.0 { channel[(a + 1) % len] } else { 0.0 });
                out[i] = v + (next - v) * part;
            }
        }
    }

    /// Takes in a block and is ready for the next.
    pub fn take(&mut self, input: &Bus, all: &Arc<AtomicUsize>) {
        self.widen(if input.is_silent { 1 } else { input.channels.len() }, all);
        if self.len() > 0 {
            self.write(input);
            self.at = (self.at + BLOCK) % self.len();
        }
        self.quiet = if input.is_silent { self.quiet.saturating_add(1) } else { 0 };
    }

    fn ready(&mut self, time: &Param, rate: f64, all: &Arc<AtomicUsize>) {
        let most = time.values.iter().fold(0.0_f32, |a, b| a.max(*b));
        self.grow((f64::from(most).min(self.most) * rate).ceil() as usize + 1, all);
    }

    /// In a loop: what comes out does not depend on this block, so at least one block later.
    pub fn give(&mut self, time: &Param, rate: f64, out: &mut Bus, all: &Arc<AtomicUsize>) {
        self.ready(time, rate, all);
        self.read(time, BLOCK as f64, rate, out);
    }

    fn run(&mut self, time: &Param, rate: f64, input: &Bus, out: &mut Bus, all: &Arc<AtomicUsize>) {
        self.ready(time, rate, all);
        self.widen(if input.is_silent { 1 } else { input.channels.len() }, all);
        if self.len() > 0 {
            self.write(input);
        }
        self.quiet = if input.is_silent { self.quiet.saturating_add(1) } else { 0 };
        self.read(time, 0.0, rate, out);
        if self.len() > 0 {
            self.at = (self.at + BLOCK) % self.len();
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct Compressor {
    /// How much it takes away now, in decibels, for script.
    reduction: Arc<AtomicU32>,
    now: f64,
    ahead: Vec<Vec<f32>>,
    at: usize,
    quiet: usize,
}

/// The time that it looks ahead.
const AHEAD: f64 = 0.006;

impl Compressor {
    pub fn new(reduction: Arc<AtomicU32>) -> Compressor {
        Compressor { reduction, ..Compressor::default() }
    }

    fn run(&mut self, params: &[Param], input: &Bus, out: &mut Bus, rate: f64) {
        let [threshold, knee, ratio, attack, release] = [0, 1, 2, 3, 4].map(|i| f64::from(params[i].first()));
        let len = ((AHEAD * rate) as usize).max(1);
        self.quiet = if input.is_silent { self.quiet.saturating_add(1) } else { 0 };
        let count = if input.is_silent { self.ahead.len().max(1) } else { input.channels.len() };
        out.clear(count);
        if self.quiet * BLOCK > len + BLOCK {
            self.now = 0.0;
            self.reduction.store(0, Ordering::Relaxed);
            return;
        }
        out.is_silent = false;
        self.ahead.resize_with(count, || vec![0.0; len]);
        // Decibels that come out for those that go in.
        let curve = |x: f64| {
            if x < threshold {
                x
            } else if x < threshold + knee {
                let over = x - threshold;
                x + (1.0 / ratio - 1.0) * over * over / (2.0 * knee)
            } else {
                threshold + knee / 2.0 * (1.0 + 1.0 / ratio) + (x - threshold - knee) / ratio
            }
        };
        let makeup = -0.6 * curve(0.0);
        let pace = |time: f64| 1.0 - (-1.0 / (time.max(1e-4) * rate)).exp();
        let (faster, slower) = (pace(attack), pace(release));
        for i in 0..BLOCK {
            let level = input.channels.iter().fold(0.0_f32, |top, c| top.max(c[i].abs()));
            let decibels = 20.0 * f64::from(level).max(1e-6).log10();
            let wanted = curve(decibels) - decibels;
            self.now += (wanted - self.now) * if wanted < self.now { faster } else { slower };
            let factor = 10_f64.powf((self.now + makeup) / 20.0) as f32;
            for (c, (ahead, out)) in self.ahead.iter_mut().zip(&mut out.channels).enumerate() {
                out[i] = ahead[self.at] * factor;
                ahead[self.at] = input.channels.get(c).map_or(0.0, |b| b[i]);
            }
            self.at = (self.at + 1) % len;
        }
        self.reduction.store((self.now as f32).to_bits(), Ordering::Relaxed);
    }
}

// ----- places -----

#[derive(Clone, Copy, Debug)]
pub(crate) struct Panning {
    /// 0 linear, 1 inverse, 2 exponential.
    pub model: u32,
    pub reference: f64,
    pub most: f64,
    pub rolloff: f64,
    pub inner: f64,
    pub outer: f64,
    pub outside: f64,
}

type Vector = [f64; 3];

fn dot(a: Vector, b: Vector) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: Vector, b: Vector) -> Vector {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

fn unit(a: Vector) -> Vector {
    let length = dot(a, a).sqrt();
    if length > 0.0 && length.is_finite() { a.map(|v| v / length) } else { [0.0; 3] }
}

/// Position, forward and up of the listener.
pub(crate) type Listener = [Vector; 3];

impl Panning {
    /// Degrees to the side, and how loud.
    fn hear(&self, position: Vector, orientation: Vector, listener: &Listener) -> (f64, f64) {
        let [place, forward, up] = *listener;
        let way: Vector = std::array::from_fn(|i| position[i] - place[i]);
        let distance = dot(way, way).sqrt();
        let to = unit(way);
        // To the side.
        let right = unit(cross(forward, up));
        let over = cross(right, unit(forward));
        let height = dot(to, over);
        let flat = unit(std::array::from_fn(|i| to[i] - height * over[i]));
        let mut azimuth = 0.0;
        if dot(flat, flat) > 0.0 && dot(right, right) > 0.0 {
            azimuth = dot(flat, right).clamp(-1.0, 1.0).acos().to_degrees();
            if dot(flat, unit(forward)) < 0.0 {
                azimuth = 360.0 - azimuth;
            }
            azimuth = if azimuth <= 270.0 { 90.0 - azimuth } else { 450.0 - azimuth };
        }
        let (near, far) = (self.reference.min(self.most), self.reference.max(self.most));
        let loud = match self.model {
            0 if far > near => 1.0 - self.rolloff.clamp(0.0, 1.0) * (distance.clamp(near, far) - near) / (far - near),
            0 => 1.0 - self.rolloff.clamp(0.0, 1.0),
            1 if self.reference > 0.0 => self.reference / (self.reference + self.rolloff * (distance.max(self.reference) - self.reference)),
            2 if self.reference > 0.0 => (distance.max(self.reference) / self.reference).powf(-self.rolloff),
            _ => 0.0,
        };
        let mut cone = 1.0;
        if dot(orientation, orientation) > 0.0 && (self.inner < 360.0 || self.outer < 360.0) {
            let angle = dot(unit(orientation), to.map(|v| -v)).clamp(-1.0, 1.0).acos().to_degrees();
            let (inner, outer) = (self.inner.abs() / 2.0, self.outer.abs() / 2.0);
            cone = if angle <= inner {
                1.0
            } else if angle >= outer {
                self.outside
            } else {
                let part = (angle - inner) / (outer - inner);
                1.0 - part + self.outside * part
            };
        }
        let loud = loud * cone;
        (if azimuth.is_finite() { azimuth } else { 0.0 }, if loud.is_finite() { loud } else { 0.0 })
    }
}

/// How much of the left and the right input goes to the left and the right output.
type Balance = [f32; 4];

fn balance(place: f64, is_mono: bool) -> Balance {
    // From -1 to 1.
    let place = place.clamp(-1.0, 1.0);
    let part = if is_mono { (place + 1.0) / 2.0 } else if place <= 0.0 { place + 1.0 } else { place };
    let (sin, cos) = (part * std::f64::consts::FRAC_PI_2).sin_cos();
    let (sin, cos) = (sin as f32, cos as f32);
    // Left to left, right to left, left to right, right to right.
    match (is_mono, place <= 0.0) {
        (true, _) => [cos, 0.0, sin, 0.0],
        (false, true) => [1.0, cos, 0.0, sin],
        (false, false) => [cos, 0.0, sin, 1.0],
    }
}

fn pan(input: &Bus, out: &mut Bus, mut at: impl FnMut(usize) -> Balance) {
    out.clear(2);
    out.is_silent = input.is_silent;
    if input.is_silent {
        return;
    }
    let left = &input.channels[0];
    let right = input.channels.get(1).unwrap_or(&SILENCE);
    for i in 0..BLOCK {
        let [ll, rl, lr, rr] = at(i);
        out.channels[0][i] = left[i] * ll + right[i] * rl;
        out.channels[1][i] = left[i] * lr + right[i] * rr;
    }
}

// ----- what script looks at -----

/// Longest look back of an `AnalyserNode`.
pub(crate) const LOOK: usize = 32_768;

/// The last samples that have gone by.
#[derive(Debug, Default)]
pub(crate) struct Seen {
    samples: Vec<f32>,
    room: Option<Held>,
    at: usize,
    /// Goes up with each block.
    pub turn: u64,
}

impl Seen {
    /// The last so many, the newest at the end.
    pub fn last(&self, count: usize) -> Vec<f32> {
        if self.samples.is_empty() {
            return vec![0.0; count];
        }
        (0..count).map(|i| self.samples[(self.at + 2 * LOOK - count + i) % LOOK]).collect()
    }

    fn add(&mut self, input: &Bus, held: &Arc<AtomicUsize>) {
        self.turn += 1;
        if self.samples.is_empty() {
            if input.is_silent {
                return;
            }
            let Some(room) = Held::take(held, LOOK * 4) else {
                return;
            };
            self.room = Some(room);
            self.samples.resize(LOOK, 0.0);
        }
        let mut one = Bus::default();
        one.add(input, false);
        self.samples[self.at..self.at + BLOCK].copy_from_slice(&one.channels[0]);
        self.at = (self.at + BLOCK) % LOOK;
    }
}

/// A media destination has no speaker output. Carry fractional sample
/// positions across render quanta when the graph does not run at 48 kHz.
pub(crate) struct Stream {
    feed: Arc<dyn crate::TrackFeed>,
    phase: f64,
    previous: [f32; 2],
}

impl Stream {
    pub fn new(feed: Arc<dyn crate::TrackFeed>) -> Self {
        Self {
            feed,
            phase: 0.,
            previous: [0.; 2],
        }
    }

    pub fn wanted(&self) -> bool {
        self.feed.wanted()
    }

    fn send(&mut self, input: &Bus, rate: f64) {
        if !self.wanted() {
            return;
        }
        let channels = input.channels.len().min(2);
        let mut samples = Vec::new();
        for i in 0..BLOCK {
            let mut frame = [0.; 2];
            for (dst, src) in frame.iter_mut().zip(&input.channels) {
                if src[i].is_finite() {
                    *dst = src[i].clamp(-1., 1.);
                }
            }
            self.phase += 48000.;
            while self.phase >= rate {
                self.phase -= rate;
                for (&v, prev) in frame.iter().zip(self.previous).take(channels) {
                    samples.push(v + (prev - v) * (self.phase / 48000.) as f32);
                }
            }
            self.previous = frame;
        }
        if channels == 2 {
            self.feed.stereo(samples.into());
        } else {
            self.feed
                .send(lean_sys::capture::Caught::Sound(samples.into()));
        }
    }
}

#[test]
fn destination_preserves_opposite_channels() {
    struct Feed;
    impl crate::TrackFeed for Feed {
        fn wanted(&self) -> bool {
            true
        }
        fn send(&self, piece: lean_sys::capture::Caught) {
            assert!(matches!(piece, lean_sys::capture::Caught::Ended));
        }
        fn stereo(&self, samples: Arc<[f32]>) {
            assert_eq!(samples.as_ref(), [0.5, -0.5].repeat(BLOCK));
        }
    }
    let input = Bus {
        channels: vec![[0.5; BLOCK], [-0.5; BLOCK]],
        is_silent: false,
    };
    Stream::new(Arc::new(Feed)).send(&input, 48000.);
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.feed.send(lean_sys::capture::Caught::Ended);
    }
}

// ----- all kinds -----

pub(crate) enum Kind {
    Worklet(Box<super::worklet::Processor>),
    /// The destination and everything that hands on what comes.
    Through,
    Stream(Stream),
    Listener,
    Gain,
    Player(Box<Player>),
    Oscillator(Oscillator),
    Constant(Times),
    Filter(Filter),
    Analyser(Arc<Mutex<Seen>>),
    Stereo,
    Panner(Panning, Option<Balance>),
    Compressor(Compressor),
    Delay(Delay),
    Convolver(Option<Box<Room>>, usize),
    Shaper(Option<Arc<Curve>>),
    Splitter,
    Merger,
    Media(Vec<Arc<dyn AudioTap>>),
}

/// What a block needs besides samples.
pub(crate) struct Moment<'a> {
    pub t: f64,
    /// Seconds of one frame.
    pub frame: f64,
    pub listener: &'a Listener,
    pub held: &'a Arc<AtomicUsize>,
}

impl Kind {
    pub fn times(&mut self) -> Option<&mut Times> {
        match self {
            Kind::Player(p) => Some(&mut p.times),
            Kind::Oscillator(o) => Some(&mut o.times),
            Kind::Constant(times) => Some(times),
            _ => None,
        }
    }

    /// How long something may come out after nothing has come in, in frames.
    pub fn tail(&self, rate: f64) -> usize {
        match self {
            Kind::Delay(d) => d.len(),
            Kind::Convolver(Some(room), _) => room.response.blocks() * BLOCK,
            Kind::Filter(_) => rate as usize,
            Kind::Compressor(_) => (rate / 50.0) as usize,
            _ => 0,
        }
    }

    /// Computes a block. Returns whether a source is over.
    pub fn run(&mut self, params: &[Param], inputs: &[Bus], outs: &mut [Bus], m: &Moment) -> bool {
        let rate = 1.0 / m.frame;
        let nothing = Bus::default();
        let input = inputs.first().unwrap_or(&nothing);
        if let Kind::Splitter = self {
            for (i, out) in outs.iter_mut().enumerate() {
                out.clear(1);
                if let Some(channel) = input.channels.get(i).filter(|_| !input.is_silent) {
                    out.channels[0] = *channel;
                    out.is_silent = false;
                }
            }
            return false;
        }
        let Some(out) = outs.first_mut() else { return false };
        match self {
            Kind::Through => out.clone_from(input),
            Kind::Stream(stream) => stream.send(input, rate),
            Kind::Listener | Kind::Splitter | Kind::Worklet(_) => {}
            Kind::Gain => {
                let gain = &params[0];
                out.clear(input.channels.len());
                if input.is_silent || (gain.is_constant && gain.first() == 0.0) {
                    return false;
                }
                out.is_silent = false;
                for (out, input) in out.channels.iter_mut().zip(&input.channels) {
                    out.iter_mut().zip(input.iter().zip(&gain.values)).for_each(|(o, (i, g))| *o = i * g);
                }
            }
            Kind::Player(player) => return player.run(params, out, m.t, m.frame),
            Kind::Oscillator(oscillator) => return oscillator.run(params, out, m.t, m.frame),
            Kind::Constant(times) => {
                let (from, to, over) = times.part(m.t, m.frame);
                out.clear(1);
                if from < to {
                    out.is_silent = false;
                    out.channels[0][from..to].copy_from_slice(&params[0].values[from..to]);
                }
                return over;
            }
            Kind::Filter(filter) => filter.run(params, input, out, m.frame),
            Kind::Analyser(seen) => {
                seen.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .add(input, m.held);
                out.clone_from(input);
            }
            Kind::Stereo => {
                let is_mono = input.channels.len() == 1;
                let place = &params[0];
                let first = balance(f64::from(place.first()), is_mono);
                pan(input, out, |i| if place.is_constant { first } else { balance(f64::from(place.values[i]), is_mono) });
            }
            Kind::Panner(panning, last) => {
                let at = |from: usize| std::array::from_fn(|i| f64::from(params[from + i].first()));
                let (azimuth, loud) = panning.hear(at(0), at(3), m.listener);
                // What is behind sounds as from the front.
                let azimuth = if azimuth.abs() > 90.0 { azimuth.signum() * (180.0 - azimuth.abs()) } else { azimuth };
                let to = balance(azimuth / 90.0, input.channels.len() == 1).map(|v| v * loud as f32);
                let from = last.replace(to).unwrap_or(to);
                pan(input, out, |i| std::array::from_fn(|k| from[k] + (to[k] - from[k]) * (i + 1) as f32 / BLOCK as f32));
            }
            Kind::Compressor(compressor) => compressor.run(params, input, out, rate),
            Kind::Delay(delay) => delay.run(&params[0], rate, input, out, m.held),
            Kind::Convolver(None, _) => out.clear(1),
            Kind::Convolver(Some(room), quiet) => {
                *quiet = if input.is_silent { quiet.saturating_add(1) } else { 0 };
                if *quiet > room.response.blocks() {
                    return { out.clear(1); false };
                }
                out.channels = room.run(&input.channels[..input.channels.len().min(2)]);
                out.is_silent = false;
            }
            Kind::Shaper(curve) => {
                out.clone_from(input);
                let Some(curve) = curve.as_ref().filter(|c| !c.is_empty()) else { return false };
                let last = curve.len() - 1;
                // Silence may become something else.
                out.is_silent = false;
                for v in out.channels.iter_mut().flatten() {
                    let place = (v.clamp(-1.0, 1.0) + 1.0) / 2.0 * last as f32;
                    let i = (place as usize).min(last);
                    *v = curve[i] + (curve[(i + 1).min(last)] - curve[i]) * (place - i as f32);
                }
            }
            Kind::Merger => {
                out.clear(inputs.len());
                for (input, out) in inputs.iter().zip(&mut out.channels) {
                    *out = input.channels[0];
                }
                out.is_silent = inputs.iter().all(|i| i.is_silent);
            }
            Kind::Media(taps) => {
                out.clear(2);
                let mut samples = [0.0; 2 * BLOCK];
                for tap in taps {
                    let frames = tap.read(&mut samples, rate).min(BLOCK);
                    for i in 0..frames {
                        out.channels[0][i] += samples[2 * i];
                        out.channels[1][i] += samples[2 * i + 1];
                    }
                    out.is_silent &= frames == 0;
                }
            }
        }
        false
    }

    pub fn room(response: Option<Arc<Response>>) -> Kind {
        Kind::Convolver(response.map(|r| Box::new(Room::new(r))), 0)
    }
}

#[test]
fn a_player_without_samples_clears_the_previous_block() {
    let mut out = Bus {
        channels: vec![[1.; BLOCK]; 2],
        is_silent: false,
    };
    Player::default().run(&[], &mut out, 0., 1. / 8000.);
    assert!(out.is_silent);
    assert_eq!(out.channels, [SILENCE]);
}

#[test]
fn analyser_storage_counts_until_released() {
    let held = Arc::new(AtomicUsize::new(MAX_HELD - LOOK * 4));
    let input = Bus {
        channels: vec![[1.; BLOCK]],
        is_silent: false,
    };
    let mut look = super::Look::default();
    let seen = look.seen.clone();
    seen.lock().unwrap().add(&input, &held);
    assert_eq!(held.load(Ordering::Relaxed), MAX_HELD);
    assert!(look.resize(LOOK / 2, &held).is_none());
    assert_eq!(look.levels.capacity(), 0);
    held.fetch_sub(LOOK * 2, Ordering::Relaxed);
    look.resize(LOOK / 2, &held).unwrap();
    assert_eq!(held.load(Ordering::Relaxed), MAX_HELD);
    drop(look);
    assert_eq!(held.load(Ordering::Relaxed), MAX_HELD - LOOK * 2);
    drop(seen);
    assert_eq!(held.load(Ordering::Relaxed), MAX_HELD - LOOK * 6);
}
