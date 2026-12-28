//! Sound files. What comes out is played by `lean_sys::audio::Speaker`, in the
//! process of the browser: it only gets samples.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lean_ipc::media::{News, Order, MAX_READ};
use lean_sys::audio::{Samples, Source};
use lean_sys::Decodes;

use crate::client::{lock, mind, Denied, Live, Slot, CROWDED};

/// Time that the process may take for one thing, without what the file takes to
/// arrive.
const OPEN: Duration = Duration::from_secs(20);
const READ: Duration = Duration::from_secs(5);
/// How often one thing is tried again because the browser has ended the process
/// just then.
const AGAIN: u32 = 3;
/// Pieces of the file that it may ask for at each: those of 2 GB, as some files
/// are read through when they are opened.
const MAX_ASKED: usize = 1 << 16;

/// What the file is.
#[derive(Clone, Copy, PartialEq)]
struct Facts {
    rate: f64,
    channels: u32,
    frames: u64,
}

/// A sound file, decoded in a process of its own.
pub struct Decoder {
    source: Arc<dyn Source>,
    slot: Arc<Mutex<Slot>>,
    facts: Facts,
    /// The next frame.
    at: u64,
    /// Its process has crashed, or was killed for what it did. There is no
    /// second one for this file.
    lost: bool,
}

/// Waits for the answer and meanwhile gives the process what it asks for.
fn answer(live: &mut Live, source: &dyn Source, patience: Duration) -> Option<News> {
    let mut left = patience;
    for _ in 0..MAX_ASKED {
        let begun = Instant::now();
        let news = live.next(begun + left)?;
        left = left.saturating_sub(begun.elapsed());
        let News::Want { at, length } = news else { return Some(news) };
        let mut bytes = vec![0; length as usize];
        // May wait for the network, which is not the fault of the process.
        let n = source.read_at(at, &mut bytes).min(bytes.len());
        bytes.truncate(n);
        live.send(Instant::now() + READ, Order::Bytes(bytes))?;
    }
    None
}

fn ask(live: &mut Live, source: &dyn Source, order: Order, patience: Duration) -> Option<News> {
    live.ask();
    live.send(Instant::now() + READ, order)?;
    answer(live, source, patience)
}

fn open(source: &dyn Source) -> Result<(Live, Facts), Denied> {
    let mut live = Live::start(Decodes::Sound, CROWDED)?;
    match ask(&mut live, source, Order::Sound(source.len()), OPEN) {
        Some(News::Opened { rate, channels, frames }) => Ok((live, Facts { rate, channels, frames })),
        Some(News::Nothing) => Err(Denied::Unfit),
        // It has ended, takes too long, or has said something wrong.
        _ => Err(Denied::Lost),
    }
}

fn seek(live: &mut Live, source: &dyn Source, frame: u64) -> Option<bool> {
    match ask(live, source, Order::Seek(frame), OPEN)? {
        News::Done => Some(true),
        News::Nothing => Some(false),
        _ => None,
    }
}

impl Decoder {
    /// Opens a file of one of the kinds that are allowed.
    pub fn open(source: Arc<dyn Source>) -> Result<Decoder, Denied> {
        let mut head = [0; 12];
        let n = source.read_at(0, &mut head).min(head.len());
        if !head[..n].starts_with(b"OggS") && !lean_sys::audio::is_known(&head[..n]) {
            return Err(Denied::Unfit);
        }
        let (live, facts) = open(&*source)?;
        let slot = Arc::new(Mutex::new(Slot { live: Some(live), used: Some(Instant::now()) }));
        mind(&slot);
        Ok(Decoder { source, slot, facts, at: 0, lost: false })
    }

    /// Samples per second.
    pub fn rate(&self) -> f64 {
        self.facts.rate
    }

    /// 1 or 2.
    pub fn channels(&self) -> u32 {
        self.facts.channels
    }

    /// Length in frames, for some files an estimate.
    pub fn frames(&self) -> u64 {
        self.facts.frames
    }

    /// Number of the process that decodes it, if there is one now.
    pub fn process(&self) -> Option<u32> {
        lock(&self.slot).live.as_ref().map(Live::id)
    }

    /// Whether its process has crashed, or was killed for what it did. Then
    /// nothing more comes of this file.
    pub fn is_lost(&self) -> bool {
        self.lost
    }

    /// Ends its process. It goes on in a new one when it is read again.
    pub fn rest(&self) {
        let live = lock(&self.slot).live.take();
        // Waits for its end, without the lock.
        drop(live);
    }

    /// Does something with the process, which is started again if it has ended
    /// for lack of work. If that fails the file is lost.
    fn with<T>(&mut self, work: impl Fn(&mut Live, &dyn Source) -> Option<T>) -> Option<T> {
        if self.lost {
            return None;
        }
        let mut slot = lock(&self.slot);
        let (mut new, mut done) = (false, None);
        for _ in 0..AGAIN {
            if slot.live.is_none() {
                new = true;
                slot.live = open(&*self.source)
                    .ok()
                    .filter(|(_, facts)| *facts == self.facts)
                    .and_then(|(mut live, _)| seek(&mut live, &*self.source, self.at)?.then_some(live));
            }
            let Some(live) = slot.live.as_mut() else { break };
            done = work(live, &*self.source);
            if done.is_some() || !live.is_dismissed() {
                break;
            }
            // Ended by the browser before it was asked. That is not its fault.
            slot.live = None;
        }
        slot.used = Some(Instant::now());
        if done.is_none() {
            // Killed here.
            slot.live = None;
            self.lost = true;
        }
        drop(slot);
        if new && !self.lost {
            mind(&self.slot);
        }
        done
    }

    /// Goes to a frame.
    pub fn seek(&mut self, frame: u64) -> bool {
        let frame = frame.min(self.facts.frames);
        let done = self.with(|live, source| seek(live, source, frame)) == Some(true);
        if done {
            self.at = frame;
        }
        done
    }

    /// Fills `into` with interleaved samples and returns the number of frames; 0
    /// at the end, for damaged data, and when the file is lost.
    pub fn read(&mut self, into: &mut [i16]) -> usize {
        let channels = self.facts.channels.max(1) as usize;
        let frames = (into.len() / channels).min(MAX_READ as usize);
        if frames == 0 {
            return 0;
        }
        let read = self.with(|live, source| match ask(live, source, Order::Read(frames as u32), READ)? {
            // Whole frames, and no more than there is room for.
            News::Samples(bytes) if bytes.len() % (channels * 2) == 0 && bytes.len() <= frames * channels * 2 => Some(bytes),
            _ => None,
        });
        let bytes = read.unwrap_or_default();
        for (sample, bytes) in into.iter_mut().zip(bytes.as_chunks::<2>().0) {
            *sample = i16::from_le_bytes(*bytes);
        }
        let frames = bytes.len() / (channels * 2);
        self.at = self.at.saturating_add(frames as u64);
        frames
    }
}

impl Samples for Decoder {
    fn channels(&self) -> u32 {
        Decoder::channels(self)
    }

    fn read(&mut self, into: &mut [i16]) -> usize {
        Decoder::read(self, into)
    }
}
