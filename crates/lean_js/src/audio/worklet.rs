//! Only owned samples cross from the graph to the worker. Live output runs in
//! bursts of up to four 1024-frame pieces. Give the worker that much lead,
//! then take exactly the block due, discarding late answers even after a seek.
use super::engine::Range;
use super::nodes::{Bus, Held};
use super::param::{Param, BLOCK};
use super::{floats, given, messages, whole, Args, AudioMail, Event, Mail, Mailbox};
use std::collections::VecDeque;
use std::sync::atomic::AtomicUsize;
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{Arc, Weak};
use std::time::Duration;

const LEAD: usize = 32;
type Answer = (Vec<u8>, Held, bool);

pub(crate) struct Processor {
    pub ranges: Vec<Range>,
    mail: Weak<Mailbox>,
    id: u32,
    channels: Vec<usize>,
    pub offline: bool,
    pub stopped: bool,
    pending: VecDeque<(u64, Receiver<Answer>)>,
    deferred: VecDeque<AudioMail>,
    outstanding: Arc<()>,
}

pub(crate) struct Quantum {
    id: u32,
    frame: u64,
    samples: Vec<f32>,
    output: usize,
    reply: SyncSender<Answer>,
    room: Held,
    _ticket: Arc<()>,
}

impl Processor {
    pub fn new(scope: &v8::PinScope, args: &Args) -> Option<Box<Self>> {
        let worker = whole(scope, args, 7);
        let mail = crate::ffi::shared(scope)
            .workers
            .borrow()
            .handles()
            .into_iter()
            .find(|h| h.id() == worker)?
            .worklet_mail()?;
        let inputs = whole(scope, args, 3) as usize;
        let outputs = whole(scope, args, 4) as usize;
        if inputs > 8 || outputs > 8 || inputs + outputs == 0 {
            return None;
        }
        let view = v8::Local::<v8::Float32Array>::try_from(args.get(6)).ok()?;
        if view.byte_length() > 4 * (8 + 4 * 64) {
            return None;
        }
        let data = floats(args.get(6))?;
        let channels = data
            .get(..outputs)?
            .iter()
            .map(|n| (*n as usize).min(32))
            .collect();
        let mut ranges = Vec::new();
        for &[first, min, max, slow] in data.get(outputs..)?.as_chunks::<4>().0 {
            if !(min <= first
                && first <= max
                && first.is_finite()
                && min.is_finite()
                && max.is_finite())
            {
                return None;
            }
            ranges.push((first, min, max, slow != 0.0));
        }
        Some(Box::new(Self {
            ranges,
            mail,
            id: whole(scope, args, 8),
            channels,
            offline: false,
            stopped: false,
            pending: VecDeque::new(),
            deferred: VecDeque::new(),
            outstanding: Arc::new(()),
        }))
    }

    pub fn run(
        &mut self,
        frame: u64,
        inputs: &[Bus],
        params: &[Param],
        outs: &mut [Bus],
        held: &Arc<AtomicUsize>,
    ) {
        let automatic = inputs.first().map_or(1, |b| b.channels.len());
        for (out, &n) in outs.iter_mut().zip(&self.channels) {
            out.clear(if n == 0 { automatic } else { n });
        }
        if self.stopped {
            return;
        }
        let Some(mail) = self.mail.upgrade().filter(|m| !m.is_stopped()) else {
            self.stopped = true;
            return;
        };
        if !self.offline {
            while self.pending.front().is_some_and(|(due, _)| *due <= frame) {
                if let Some((due, rx)) = self.pending.pop_front() {
                    if due == frame {
                        if let Ok((bytes, _room, active)) = rx.try_recv() {
                            copy(&bytes, outs);
                            if !active {
                                self.stopped = true;
                                self.pending.clear();
                                self.deferred.clear();
                                return;
                            }
                        }
                    }
                }
            }
        }
        // Expiring a reply does not remove its request from a stalled worker.
        if Arc::strong_count(&self.outstanding) > LEAD {
            if !self.deferred.is_empty() {
                mail.try_audio(&mut self.deferred);
            }
            return;
        }
        let output = outs.iter().map(|b| b.channels.len()).sum::<usize>() * BLOCK;
        let size = inputs.len()
            + outs.len()
            + params.len()
            + output
            + inputs
                .iter()
                .map(|b| b.channels.len() * BLOCK)
                .sum::<usize>()
            + params.len() * BLOCK;
        let Some(room) = Held::take(held, size * 4 + 256) else {
            return;
        };
        // Header of widths, then planar input, automation and zeroed output.
        let mut samples = Vec::with_capacity(size);
        samples.extend(
            inputs
                .iter()
                .chain(outs.iter())
                .map(|b| b.channels.len() as f32),
        );
        samples.extend(
            params
                .iter()
                .map(|p| if p.is_constant { 1.0 } else { BLOCK as f32 }),
        );
        for input in inputs {
            samples.extend_from_slice(input.channels.as_flattened());
        }
        for p in params {
            if p.is_constant {
                samples.push(p.first());
            } else {
                samples.extend_from_slice(&p.values);
            }
        }
        samples.resize(samples.len() + output, 0.0);
        let (reply, rx) = sync_channel(1);
        let job = AudioMail::Process(Box::new(Quantum {
            id: self.id,
            frame,
            samples,
            output,
            reply,
            room,
            _ticket: self.outstanding.clone(),
        }));
        if self.offline {
            // No loudspeaker here. Preserve sample alignment, but abandon a
            // wedged processor once, not once per remaining block.
            mail.push(Mail::Audio(job));
            match rx.recv_timeout(Duration::from_millis(500)) {
                Ok((bytes, _room, active)) => {
                    copy(&bytes, outs);
                    self.stopped = !active;
                }
                Err(_) => self.stopped = true,
            }
        } else {
            // Contention with the worker taking another message should not
            // cost a block. Retry the batch in order on the next quantum.
            self.deferred.push_back(job);
            mail.try_audio(&mut self.deferred);
            self.pending
                .push_back((frame.saturating_add((LEAD * BLOCK) as u64), rx));
        }
    }
}

fn copy(bytes: &[u8], outs: &mut [Bus]) {
    let mut values = bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|v| f32::from_ne_bytes(*v));
    for bus in outs {
        for sample in bus.channels.as_flattened_mut() {
            let Some(v) = values.next() else { return };
            if v.is_finite() {
                *sample = v;
                bus.is_silent &= v == 0.0;
            }
        }
    }
}

/// On the worker thread. Never trust a buffer still to exist after calling JS.
pub(super) fn deliver(scope: &mut v8::PinScope, job: Box<Quantum>) {
    let Some(value) = given(scope, &job.samples) else {
        return;
    };
    let Ok(view) = v8::Local::<v8::Uint8Array>::try_from(value) else {
        return;
    };
    let frame = v8::Number::new(scope, job.frame as f64).into();
    let active = messages::tell(scope, Event::Audio, job.id, &[frame, value]);
    let mut bytes = vec![0; job.output * 4];
    if view.byte_length() == job.samples.len() * 4 {
        let start = view.byte_length().saturating_sub(bytes.len());
        if let Some(buffer) = view.buffer(scope) {
            if let Some(output) = v8::Uint8Array::new(scope, buffer, start, bytes.len()) {
                output.copy_contents(&mut bytes);
            }
        }
    }
    let _ = job.reply.try_send((bytes, job.room, active));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_worklet_discards_late_replies_and_bounds_outstanding_blocks() {
        let mail = Arc::<Mailbox>::default();
        let held = Arc::default();
        let mut processor = Processor {
            ranges: vec![],
            mail: Arc::downgrade(&mail),
            id: 1,
            channels: vec![1],
            offline: false,
            stopped: false,
            pending: VecDeque::new(),
            deferred: VecDeque::new(),
            outstanding: Arc::new(()),
        };
        let mut outs = [Bus::default()];
        let mut next = |i| {
            processor.run((i * BLOCK) as u64, &[], &[], &mut outs, &held);
            outs[0].channels[0][0]
        };
        for i in 0..=LEAD {
            assert_eq!(next(i), 0.);
        }
        let answer = |v: f32| {
            let Some(Mail::Audio(AudioMail::Process(job))) = mail.take() else {
                panic!("missing quantum");
            };
            job.reply
                .try_send((v.to_ne_bytes().repeat(BLOCK), job.room, true))
                .is_ok()
        };
        assert!(!answer(1.));
        assert!(answer(0.5));
        assert_eq!(next(LEAD + 1), 0.5);
        for i in LEAD + 2..LEAD * 10 {
            assert_eq!(next(i), 0.);
        }
        assert_eq!(std::iter::from_fn(|| mail.take()).count(), LEAD);
    }
}
