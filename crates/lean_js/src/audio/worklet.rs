//! The graph thread renders ahead of the loudspeaker (thread::AHEAD).
//! All processors in a context share one worker and one deadline per block.
use super::engine::Range;
use super::nodes::{Bus, Held};
use super::param::{Param, BLOCK};
use super::{floats, given, messages, whole, Args, AudioMail, Event, Mail, Mailbox};
use std::sync::atomic::AtomicUsize;
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

type Answer = (Vec<u8>, Held, bool);

pub(crate) struct Processor {
    pub ranges: Vec<Range>,
    mail: Weak<Mailbox>,
    id: u32,
    channels: Vec<usize>,
    pub offline: bool,
    pub stopped: bool,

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
        deadline: &mut Option<Instant>,
        rate: f64,
    ) -> bool {
        let automatic = inputs.first().map_or(1, |b| b.channels.len().max(1));
        for (out, &n) in outs.iter_mut().zip(&self.channels) {
            out.clear(if n == 0 { automatic } else { n });
        }
        if self.stopped && inputs.iter().all(|b| b.channels.is_empty()) {
            return true;
        }
        let Some(mail) = self.mail.upgrade().filter(|m| !m.is_stopped()) else {
            self.stopped = true;
            return !self.offline;
        };
        // At most one unanswered job per processor even if the worker hangs.
        let until = *deadline.get_or_insert_with(|| {
            Instant::now()
                + if self.offline {
                    Duration::from_millis(500)
                } else {
                    Duration::from_secs_f64(BLOCK as f64 / rate)
                }
        });
        if Instant::now() >= until || Arc::strong_count(&self.outstanding) > 1 {
            return !self.offline;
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
            return !self.offline;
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
            mail.push(Mail::Audio(job));
        } else if !mail.try_audio(job, until) {
            return true;
        }
        match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok((bytes, _room, active)) => {
                copy(&bytes, outs);
                self.stopped = !active;
                true
            }
            Err(_) => !self.offline,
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
    drop(job._ticket);
    let _ = job.reply.try_send((bytes, job.room, active));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn processor(mail: &Arc<Mailbox>) -> Processor {
        Processor {
            ranges: vec![],
            mail: Arc::downgrade(mail),
            id: 1,
            channels: vec![1],
            offline: false,
            stopped: false,
            outstanding: Arc::new(()),
        }
    }

    #[test]
    fn stalled_worker_gets_one_deadline_and_bounded_mail() {
        let mail = Arc::<Mailbox>::default();
        let held = Arc::default();
        let mut p = processor(&mail);
        let mut outs = [Bus::default()];
        for frame in 0..10 {
            assert!(p.run(frame, &[], &[], &mut outs, &held, &mut None, 48000.));
        }
        assert_eq!(mail.len(), 1);
        let mut deadline = Some(Instant::now());
        for _ in 0..256 {
            let mut p = processor(&mail);
            p.offline = true;
            assert!(!p.run(0, &[], &[], &mut outs, &held, &mut deadline, 48000.));
        }
        assert_eq!(mail.len(), 1);
    }

    #[test]
    fn two_live_processors_keep_a_parallel_impulse_in_phase() {
        let mail = Arc::<Mailbox>::default();
        let worker = mail.clone();
        let echo = std::thread::spawn(move || {
            for _ in 0..2 {
                worker.wait(true, Some(Duration::from_secs(2)));
                let Some(Mail::Audio(AudioMail::Process(job))) = worker.take() else {
                    panic!()
                };
                let bytes = job.samples[2..2 + BLOCK]
                    .iter()
                    .flat_map(|v| v.to_ne_bytes())
                    .collect();
                assert!(job.reply.send((bytes, job.room, true)).is_ok());
            }
        });
        let mut dry = Bus::default();
        dry.channels[0][17] = 1.;
        dry.is_silent = false;
        let mut first = [Bus::default()];
        let mut second = [Bus::default()];
        let mut deadline = Some(Instant::now() + Duration::from_secs(2));
        let held = Arc::default();
        processor(&mail).run(
            0,
            std::slice::from_ref(&dry),
            &[],
            &mut first,
            &held,
            &mut deadline,
            48000.,
        );
        processor(&mail).run(0, &first, &[], &mut second, &held, &mut deadline, 48000.);
        echo.join().unwrap();
        assert_eq!(dry.channels, second[0].channels);
    }
}
