//! The thread of an `AudioContext`: computes what is to be heard a little ahead of time and
//! gives it to the loudspeaker. There is none before a context runs for the first time; it
//! waits without waking up while the context is suspended, or silent with nothing planned.

use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use super::engine::{Engine, Order};
use super::nodes::Held;
use super::param::BLOCK;
use super::{AudioHost, AudioOutput};

/// How often it looks after the output.
const TICK: Duration = Duration::from_millis(10);
/// Frames that are computed in one go, and how many may wait to be played.
const PIECE: usize = 8 * BLOCK;
const AHEAD: u64 = 4 * PIECE as u64;
/// An output that takes nothing for so long is given up, and a clock stands in.
const STUCK: Duration = Duration::from_secs(1);
/// Rests shorter than this are not worth it.
const REST: f64 = 0.2;

pub(crate) enum Word {
    /// With what it is counted with while it waits here.
    Order(Order, Option<Held>),
    /// Script wants it to run, or not.
    Run(bool),
    /// The page is frozen, or not any more.
    Freeze(bool),
    /// Computes so many frames as fast as it can, and ends. With the memory for them.
    Render(u64, Held),
    /// A player has something again.
    Wake,
}

/// News for script.
pub(crate) enum News {
    /// These sources are over.
    Ended(Vec<u32>),
    Failed,
    /// Of [`Word::Render`]: the channels, and what they are counted with.
    Rendered(Vec<Vec<f32>>, Held),
}

pub(crate) type Ear = Box<dyn Fn(News) + Send>;

/// The time of a context.
#[derive(Debug, Default)]
pub(crate) struct Clock(Mutex<(u64, Option<Instant>)>);

impl Clock {
    fn set(&self, frame: u64, runs: bool) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = (frame, runs.then(Instant::now));
    }

    /// In whole blocks.
    pub fn frame(&self, rate: f64) -> u64 {
        let (frame, since) = *self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let more = since.map_or(0.0, |at| at.elapsed().as_secs_f64() * rate);
        frame + (more / BLOCK as f64) as u64 * BLOCK as u64
    }
}

/// Where the samples go.
enum Way {
    /// How many frames it was given, and when that was last more.
    Out(Box<dyn AudioOutput>, u64, Instant),
    /// Nobody hears it: since when, and how many frames.
    Clock(Instant, u64),
}

/// Computes one piece, as samples for two loudspeakers. Returns whether it is to be heard.
fn piece(engine: &mut Engine, into: &mut [i16]) -> bool {
    let mut is_loud = false;
    for part in into.chunks_exact_mut(2 * BLOCK) {
        let channels = engine.run();
        let (left, right) = (channels.first(), channels.get(1).or(channels.first()));
        let (Some(left), Some(right)) = (left, right) else { continue };
        for (i, pair) in part.as_chunks_mut::<2>().0.iter_mut().enumerate() {
            *pair = [left[i], right[i]].map(|v| (v.clamp(-1.0, 1.0) * 32_767.0) as i16);
            is_loud |= pair.iter().any(|v| v.unsigned_abs() > 32);
        }
    }
    is_loud
}

/// Goes on until nobody can give it orders any more.
pub(crate) fn run(words: &Receiver<Word>, mut engine: Engine, clock: &Clock, host: &Arc<dyn AudioHost>, ear: &Ear) {
    let (mut is_on, mut is_frozen) = (false, false);
    let mut way: Option<Way> = None;
    // How long nothing will be heard.
    let mut rest: Option<f64> = None;
    loop {
        let runs = is_on && !is_frozen;
        let wait = match rest {
            _ if !runs => None,
            Some(seconds) if seconds > 1e6 => None,
            Some(seconds) => Some(Duration::from_secs_f64(seconds.max(0.0))),
            None => Some(TICK),
        };
        let first = match wait {
            None => words.recv().map(Some).map_err(|_| ()),
            Some(time) => match words.recv_timeout(time) {
                Ok(word) => Ok(Some(word)),
                Err(RecvTimeoutError::Timeout) => Ok(None),
                Err(RecvTimeoutError::Disconnected) => Err(()),
            },
        };
        let Ok(first) = first else { return };
        if rest.take().is_some() && runs {
            // The time went on without it.
            engine.frame = engine.frame.max(clock.frame(engine.rate));
        }
        let mut is_lost = false;
        for word in first.into_iter().chain(words.try_iter()) {
            match word {
                Word::Order(order, _held) => {
                    is_lost |= matches!(order, Order::Lost(_));
                    engine.obey(order);
                }
                Word::Run(on) => is_on = on,
                Word::Freeze(on) => is_frozen = on,
                Word::Wake => {}
                Word::Render(frames, room) => return render(words, &mut engine, frames, room, ear),
            }
        }
        if is_lost && (!is_on || is_frozen || engine.rests().is_some()) {
            // Otherwise it does that itself.
            engine.sweep();
        }
        if !is_on || is_frozen {
            way = None;
            clock.set(engine.frame, false);
            continue;
        }
        if let Some(seconds) = engine.rests().filter(|s| *s > REST) {
            way = None;
            rest = Some(seconds - REST / 2.0);
            clock.set(engine.frame, true);
            continue;
        }
        let way = way.get_or_insert_with(|| match host.open(engine.rate) {
            Some(output) => Way::Out(output, 0, Instant::now()),
            None => Way::Clock(Instant::now(), 0),
        });
        step(way, &mut engine, host);
        clock.set(engine.frame, false);
        if !engine.ended.is_empty() {
            ear(News::Ended(std::mem::take(&mut engine.ended)));
        }
    }
}

fn step(way: &mut Way, engine: &mut Engine, host: &Arc<dyn AudioHost>) {
    match way {
        Way::Out(output, given, last) => {
            let mut room = AHEAD.saturating_sub(given.saturating_sub(output.played()));
            let (before, mut is_loud) = (*given, false);
            output.fill(&mut |into| {
                let Some(into) = into.get_mut(..2 * PIECE).filter(|_| room >= PIECE as u64) else { return 0 };
                is_loud |= piece(engine, into);
                room -= PIECE as u64;
                *given += PIECE as u64;
                PIECE
            });
            if is_loud {
                host.heard();
            }
            if *given > before {
                *last = Instant::now();
            } else if last.elapsed() > STUCK {
                *way = Way::Clock(Instant::now(), 0);
            }
        }
        Way::Clock(since, given) => {
            let due = (since.elapsed().as_secs_f64() * engine.rate) as u64 + PIECE as u64;
            // After a pause of the machine it does not catch up with all of it.
            if due.saturating_sub(*given) > engine.rate as u64 {
                *given = due - engine.rate as u64 / 4;
            }
            let mut nobody = [0; 2 * PIECE];
            while *given + PIECE as u64 <= due {
                piece(engine, &mut nobody);
                *given += PIECE as u64;
            }
        }
    }
}

fn render(words: &Receiver<Word>, engine: &mut Engine, frames: u64, room: Held, ear: &Ear) {
    let mut out: Vec<Vec<f32>> = Vec::new();
    let all = usize::try_from(frames).unwrap_or(0);
    let mut left = all;
    while left > 0 {
        for _ in 0..256.min(left.div_ceil(BLOCK)) {
            // Nobody waits for it any more. A single block may take long already.
            if matches!(words.try_recv(), Err(TryRecvError::Disconnected)) {
                return;
            }
            let channels = engine.run();
            // At once, as growing lists take more than is counted.
            out.resize_with(channels.len(), || Vec::with_capacity(all));
            let count = left.min(BLOCK);
            out.iter_mut().zip(channels).for_each(|(to, from)| to.extend_from_slice(&from[..count]));
            if engine.worklet_failed {
                return ear(News::Failed);
            }
            left -= count;
        }
        if !engine.ended.is_empty() {
            ear(News::Ended(std::mem::take(&mut engine.ended)));
        }
    }
    ear(News::Rendered(out, room));
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc::channel;

    use super::super::engine::{kind, Extra, Port};
    use super::super::param::Shown;
    use super::*;

    /// An output that plays at once, and says how often it was opened.
    struct Fast(Arc<AtomicUsize>);
    struct Sink(u64);

    impl AudioHost for Fast {
        fn open(&self, _rate: f64) -> Option<Box<dyn AudioOutput>> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Some(Box::new(Sink(0)))
        }
    }

    impl AudioOutput for Sink {
        fn fill(&mut self, next: &mut dyn FnMut(&mut [i16]) -> usize) {
            let mut into = [0; 2 * PIECE];
            self.0 += next(&mut into) as u64;
        }
        fn played(&self) -> u64 {
            self.0
        }
    }

    #[test]
    fn computing_ends_with_whoever_wants_it() {
        let ((to, words), (say, heard)) = (channel(), channel());
        let mut engine = Engine::new(44_100.0, Arc::default());
        engine.obey(Order::Node { id: 0, kind: kind::DESTINATION, extra: Extra { outputs: 1, ..Extra::default() }, params: Vec::new() });
        let ear: Ear = Box::new(move |_| say.send(()).unwrap());
        drop(to);
        render(&words, &mut engine, 1 << 40, Held::take(&Arc::default(), 1).unwrap(), &ear);
        assert_eq!((engine.frame, heard.try_recv().is_err()), (0, true));
    }

    #[test]
    fn a_silent_context_rests_and_its_time_goes_on() {
        let opened = Arc::<AtomicUsize>::default();
        let (host, clock): (Arc<dyn AudioHost>, _) = (Arc::new(Fast(opened.clone())), Arc::<Clock>::default());
        let ((to, words), (say, heard)) = (channel(), channel());
        let own = clock.clone();
        let mut engine = Engine::new(44_100.0, Arc::default());
        engine.quiet = usize::MAX;
        let thread = std::thread::spawn(move || {
            let ear: Ear = Box::new(move |news| if let News::Ended(ids) = news { say.send(ids).unwrap() });
            run(&words, engine, &own, &host, &ear);
        });
        to.send(Word::Order(Order::Node { id: 0, kind: kind::DESTINATION, extra: Extra { outputs: 2, ..Extra::default() }, params: Vec::new() }, None)).unwrap();
        to.send(Word::Run(true)).unwrap();
        let count = || opened.load(std::sync::atomic::Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(count(), 0);
        let now = clock.frame(44_100.0);
        assert!(now > 1000, "{now}");
        let params = vec![Arc::new(Shown::new(1.0))];
        to.send(Word::Order(Order::Node { id: 2, kind: kind::CONSTANT, extra: Extra::default(), params }, None)).unwrap();
        to.send(Word::Order(Order::Connect { from: 2, output: 0, to: 0, port: Port::Input(0) }, None)).unwrap();
        to.send(Word::Order(Order::Start { node: 2, at: 0.0, offset: 0.0, length: None }, None)).unwrap();
        to.send(Word::Order(Order::Stop(2, 0.05), None)).unwrap();
        assert_eq!(heard.recv_timeout(Duration::from_secs(5)), Ok(vec![2]));
        assert_eq!(count(), 1);
        assert!(clock.frame(44_100.0) >= now);
        // Suspended, it stands still.
        to.send(Word::Run(false)).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        let now = clock.frame(44_100.0);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(clock.frame(44_100.0), now);
        drop(to);
        thread.join().unwrap();
    }
}
