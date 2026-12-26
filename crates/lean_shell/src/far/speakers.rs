//! For the browser: the loudspeakers of a page in a process of its own. One
//! thread has them all, as an output stays on the thread that has opened it. It
//! is there from the first one until the page goes.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use lean_ipc::devices::{SpeakerAct, SpeakerNews};
use lean_ipc::still::Down;
use lean_sys::audio::{Samples, Speaker};

use super::share::{Share, Taken};
use crate::media::SOUND;

/// Most outputs of a page at once, with its frames in other processes.
pub const MAX_SPEAKERS: usize = 16;
/// Most bytes of samples that wait for one: more than an honest page is ahead.
const ROOM: usize = 1 << 20;
/// Most bytes that wait for the thread, and what each message counts on top.
const TOTAL: usize = 8 << 20;
const EACH: usize = 64;
/// How often the thread looks what has been played.
const TICK: Duration = Duration::from_millis(20);

/// A page that was heard so long ago counts as one that plays: there are quiet passages.
const PAUSE: Duration = Duration::from_secs(10);
/// Samples are played within this time after they have come.
const AHEAD: Duration = Duration::from_secs(20);
/// What is not louder than this nobody hears, a thousandth of the most.
const SILENT: u16 = 32;

/// When the outputs of a page were heard last: by what the system has played, not by what the
/// page says.
#[derive(Clone, Debug, Default)]
pub struct Heard(Arc<Mutex<Option<Instant>>>);

impl Heard {
    fn note(&self, now: Instant) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(now);
    }

    /// Whether the page plays something that can be heard.
    pub fn is_recent(&self, now: Instant) -> bool {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).is_some_and(|at| now.saturating_duration_since(at) < PAUSE)
    }
}

/// Whether there is more than silence in samples.
fn is_loud(bytes: &[u8]) -> bool {
    bytes.as_chunks::<2>().0.iter().any(|b| i16::from_le_bytes(*b).unsigned_abs() > SILENT)
}

/// Sends to the page, and waits for room. `false` if it is gone.
type Tell = Box<dyn Fn(u64, Down) -> bool + Send>;

/// The outputs of a page. When this is dropped they are silent.
pub struct Speakers {
    /// Until the thread has begun.
    tell: Option<Tell>,
    to: Option<mpsc::Sender<(u64, SpeakerAct)>>,
    waiting: Arc<AtomicUsize>,
    share: Share,
    heard: Heard,
}

/// Samples that have come and are not with the system yet.
struct Queue {
    channels: u32,
    samples: VecDeque<i16>,
}

impl Samples for Queue {
    fn channels(&self) -> u32 {
        self.channels
    }

    fn read(&mut self, into: &mut [i16]) -> usize {
        let channels = self.channels.max(1) as usize;
        let count = into.len().min(self.samples.len()) / channels * channels;
        for (to, from) in into.iter_mut().zip(self.samples.drain(..count)) {
            *to = from;
        }
        count / channels
    }
}

struct Output {
    speaker: Speaker,
    queue: Queue,
    /// It plays from the first samples on.
    started: bool,
    told: u64,
    /// When samples have come last that are not silence, and how loud they are played.
    loud: Option<Instant>,
    volume: f32,
    /// Its place among those of the page, as long as it is there.
    _place: Taken,
}

fn weight(act: &SpeakerAct) -> usize {
    EACH + if let SpeakerAct::Samples(bytes) = act { bytes.len() } else { 0 }
}

impl Speakers {
    /// For one page process. `share` is what it may have of the outputs of the page. `tell` sends to
    /// the process and waits for room; it returns `false` if that is gone.
    pub fn new(share: Share, tell: impl Fn(u64, Down) -> bool + Send + 'static) -> Speakers {
        Speakers { tell: Some(Box::new(tell)), to: None, waiting: Arc::default(), share, heard: Heard::default() }
    }

    /// When it was heard last, also later on.
    pub fn heard(&self) -> Heard {
        self.heard.clone()
    }

    /// Does what the page wants, without waiting. An error is one that an honest
    /// page process does not make.
    pub fn act(&mut self, id: u64, act: SpeakerAct) -> Result<(), String> {
        if let Some(tell) = self.tell.take() {
            let (to, from) = mpsc::channel();
            let (waiting, share, heard) = (self.waiting.clone(), self.share.clone(), self.heard.clone());
            let thread = std::thread::Builder::new().name("page-sound".into()).stack_size(256 << 10);
            // What it plays is that of the page.
            thread.spawn(lean_sys::same_job(move || play(&from, &waiting, &share, &heard, &tell))).map_err(|e| e.to_string())?;
            self.to = Some(to);
        }
        let more = weight(&act);
        if self.waiting.fetch_add(more, Ordering::AcqRel).saturating_add(more) > TOTAL {
            return Err("too much sound waits".into());
        }
        // The thread goes when the page does.
        let _ = self.to.as_ref().map(|to| to.send((id, act)));
        Ok(())
    }
}

/// The thread.
fn play(from: &mpsc::Receiver<(u64, SpeakerAct)>, waiting: &AtomicUsize, share: &Share, heard: &Heard, tell: &Tell) {
    let mut all: BTreeMap<u64, Output> = BTreeMap::new();
    loop {
        // Without an output there is nothing to look after.
        let first = if all.is_empty() {
            match from.recv() {
                Ok(first) => Some(first),
                Err(_) => return,
            }
        } else {
            match from.recv_timeout(TICK) {
                Ok(first) => Some(first),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
        };
        for (id, act) in first.into_iter().chain(from.try_iter()) {
            waiting.fetch_sub(weight(&act), Ordering::AcqRel);
            if one(&mut all, share, id, act).is_some_and(|news| !tell(id, Down::Speaker(news))) {
                return;
            }
        }
        for (&id, output) in &mut all {
            output.speaker.fill(&mut output.queue);
            if !output.started && !output.speaker.is_empty() {
                output.started = output.speaker.start();
            }
            let played = output.speaker.played();
            if played != output.told {
                output.told = played;
                if output.volume > 0.0 && output.loud.is_some_and(|at| at.elapsed() < AHEAD) {
                    heard.note(Instant::now());
                }
                if !tell(id, Down::Speaker(SpeakerNews::Played(played))) {
                    return;
                }
            }
        }
    }
}

/// Does one thing, and returns what is to be said at once.
fn one(all: &mut BTreeMap<u64, Output>, share: &Share, id: u64, act: SpeakerAct) -> Option<SpeakerNews> {
    match act {
        SpeakerAct::Open { rate, channels, volume, speed, keeps_pitch } => {
            // One with this number is silent from now on.
            all.remove(&id);
            let Some(place) = share.take(1).filter(|_| SOUND.load(Ordering::Relaxed)) else { return Some(SpeakerNews::Ended) };
            let Some(mut speaker) = Speaker::open(rate, channels) else { return Some(SpeakerNews::Ended) };
            speaker.set_volume(f64::from(volume));
            speaker.set_rate(f64::from(speed), keeps_pitch);
            let queue = Queue { channels, samples: VecDeque::new() };
            all.insert(id, Output { speaker, queue, started: false, told: 0, loud: None, volume, _place: place });
            return Some(SpeakerNews::Opened);
        }
        SpeakerAct::Volume(volume) => {
            if let Some(output) = all.get_mut(&id) {
                output.speaker.set_volume(f64::from(volume));
                output.volume = volume;
            }
        }
        SpeakerAct::Samples(bytes) => {
            let output = all.get_mut(&id)?;
            let size = output.queue.channels as usize * 2;
            if bytes.len() % size != 0 || output.queue.samples.len() * 2 + bytes.len() > ROOM {
                all.remove(&id);
                return Some(SpeakerNews::Ended);
            }
            if is_loud(&bytes) {
                output.loud = Some(Instant::now());
            }
            output.queue.samples.extend(bytes.as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b)));
        }
        SpeakerAct::End => drop(all.remove(&id)),
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_are_given_out_in_whole_frames() {
        let mut queue = Queue { channels: 2, samples: (0..7).collect() };
        let mut into = [9; 5];
        assert_eq!(queue.read(&mut into), 2);
        assert_eq!(into, [0, 1, 2, 3, 9]);
        assert_eq!(queue.read(&mut into), 1);
        assert_eq!(queue.read(&mut into), 0);
    }

    #[test]
    fn only_what_can_be_heard_counts() {
        let bytes = |all: &[i16]| all.iter().flat_map(|s| s.to_le_bytes()).collect::<Vec<u8>>();
        assert!(!is_loud(&bytes(&[0; 100])) && !is_loud(&bytes(&[1, -1, 32])) && !is_loud(&[]));
        assert!(is_loud(&bytes(&[0, 0, 500])) && is_loud(&bytes(&[i16::MIN])));
        let (heard, now) = (Heard::default(), Instant::now());
        assert!(!heard.is_recent(now));
        heard.note(now);
        assert!(heard.is_recent(now + PAUSE / 2) && !heard.is_recent(now + PAUSE));
    }

    /// Nothing is heard in a browser that is to be silent; the clock of the page
    /// stands in then.
    #[test]
    fn a_silent_browser_opens_nothing() {
        let (to, from) = mpsc::channel();
        let mut speakers = Speakers::new(Share::new(MAX_SPEAKERS), move |id, news| to.send((id, news)).is_ok());
        let open = SpeakerAct::Open { rate: 44_100.0, channels: 2, volume: 1.0, speed: 1.0, keeps_pitch: true };
        assert!(speakers.act(1, open).is_ok());
        assert_eq!(from.recv_timeout(Duration::from_secs(5)), Ok((1, Down::Speaker(SpeakerNews::Ended))));
        assert!(speakers.act(1, SpeakerAct::Samples(vec![0; 4])).is_ok());
        let more = || SpeakerAct::Samples(vec![0; TOTAL]);
        assert!(speakers.act(1, more()).is_err());
    }
}
