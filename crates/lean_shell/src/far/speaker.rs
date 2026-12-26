//! Loudspeakers, here or at the browser: [`Speaker`] is used like the one of
//! `lean_sys`.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use lean_ipc::devices::{piece, SpeakerAct, SpeakerNews, AHEAD};
use lean_ipc::still::Up;
use lean_sys::audio::{Samples, Speaker as Own};

use super::Line;
use crate::web_audio::{Tap, TapSpeaker};

/// Time for the browser to open the output.
const OPENING: Duration = Duration::from_secs(3);

/// The output of a player.
pub(crate) enum Speaker {
    Own(Own),
    Far(FarSpeaker),
    /// Goes to an `AudioContext`.
    Tap(TapSpeaker),
}

impl Speaker {
    /// Opens the output, silent until [`start`](Self::start).
    pub fn open(rate: f64, channels: u32) -> Option<Speaker> {
        match super::line() {
            Some(line) => Some(Speaker::Far(FarSpeaker::new(line, rate, channels.clamp(1, 2)))),
            None => Own::open(rate, channels).map(Speaker::Own),
        }
    }

    /// What a player opens: the same, unless its sound goes to a context.
    pub fn of_player(tap: Option<&Arc<Tap>>, rate: f64, channels: u32) -> Option<Speaker> {
        match tap {
            Some(tap) => Some(Speaker::Tap(TapSpeaker::new(tap, rate, channels))),
            None => Speaker::open(rate, channels),
        }
    }

    pub fn set_volume(&mut self, volume: f64) {
        match self {
            Speaker::Own(s) => s.set_volume(volume),
            Speaker::Tap(s) => s.set_volume(volume),
            Speaker::Far(s) => {
                s.volume = volume.clamp(0.0, 1.0) as f32;
                if s.begun {
                    s.say(SpeakerAct::Volume(s.volume));
                }
            }
        }
    }

    /// Before [`start`](Self::start).
    pub fn set_rate(&mut self, rate: f64, keeps_pitch: bool) {
        match self {
            Speaker::Own(s) => s.set_rate(rate, keeps_pitch),
            Speaker::Tap(s) => s.set_rate(rate),
            Speaker::Far(s) => (s.speed, s.keeps_pitch) = (rate.clamp(1.0 / 32.0, 32.0) as f32, keeps_pitch),
        }
    }

    /// Takes the next samples while there is room.
    pub fn fill(&mut self, source: &mut dyn Samples) {
        match self {
            Speaker::Own(s) => s.fill(source),
            Speaker::Tap(s) => s.fill(source),
            // Until then the source is where the sound begins.
            Speaker::Far(s) => {
                if s.begun || s.begin() {
                    s.fill(source);
                }
            }
        }
    }

    /// Begins to play. `false` if there is no output.
    pub fn start(&mut self) -> bool {
        match self {
            Speaker::Own(s) => s.start(),
            Speaker::Tap(_) => true,
            Speaker::Far(s) => s.begun,
        }
    }

    /// Frames that have been played.
    pub fn played(&self) -> u64 {
        match self {
            Speaker::Own(s) => s.played(),
            Speaker::Tap(s) => s.played(),
            Speaker::Far(s) => lock(&s.shared.state).played.min(s.sent),
        }
    }

    /// Whether nothing waits to be played.
    pub fn is_empty(&self) -> bool {
        match self {
            Speaker::Own(s) => s.is_empty(),
            Speaker::Tap(s) => s.is_empty(),
            Speaker::Far(s) => {
                let state = lock(&s.shared.state);
                state.over || state.played >= s.sent
            }
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// An output that the browser has.
pub(crate) struct FarSpeaker {
    line: &'static Line,
    id: u64,
    shared: Arc<Shared>,
    rate: f64,
    channels: u32,
    volume: f32,
    speed: f32,
    keeps_pitch: bool,
    /// The browser has opened it.
    begun: bool,
    /// Frames that it was given.
    sent: u64,
    scratch: Vec<i16>,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    news: Condvar,
}

#[derive(Default)]
struct State {
    open: bool,
    over: bool,
    played: u64,
}

/// Those that are open, by the number that the browser knows them by.
static ALL: Mutex<BTreeMap<u64, Arc<Shared>>> = Mutex::new(BTreeMap::new());

impl FarSpeaker {
    fn new(line: &'static Line, rate: f64, channels: u32) -> FarSpeaker {
        static LAST: AtomicU64 = AtomicU64::new(0);
        let id = LAST.fetch_add(1, Ordering::Relaxed) + 1;
        let scratch = vec![0; piece(rate) * channels as usize];
        let shared = Arc::<Shared>::default();
        FarSpeaker { line, id, shared, rate, channels, volume: 1.0, speed: 1.0, keeps_pitch: true, begun: false, sent: 0, scratch }
    }

    fn say(&self, act: SpeakerAct) -> bool {
        self.line.send(self.id, Up::Speaker(act))
    }

    /// Has the browser open it, and waits for that. The browser may have no
    /// output, or not want to be heard.
    fn begin(&mut self) -> bool {
        lock(&ALL).insert(self.id, self.shared.clone());
        let (rate, channels, volume, speed, keeps_pitch) = (self.rate, self.channels, self.volume, self.speed, self.keeps_pitch);
        if !self.say(SpeakerAct::Open { rate, channels, volume, speed, keeps_pitch }) {
            return false;
        }
        let waits = |s: &mut State| !s.open && !s.over;
        let wait = self.shared.news.wait_timeout_while(lock(&self.shared.state), OPENING, waits);
        let state = wait.unwrap_or_else(PoisonError::into_inner).0;
        self.begun = state.open && !state.over;
        self.begun
    }

    fn fill(&mut self, source: &mut dyn Samples) {
        if source.channels() != self.channels {
            return;
        }
        let whole = self.scratch.len() / self.channels as usize;
        loop {
            {
                let state = lock(&self.shared.state);
                if state.over || self.sent.saturating_sub(state.played) > (AHEAD - 1) * whole as u64 {
                    return;
                }
            }
            let frames = source.read(&mut self.scratch).min(whole);
            if frames == 0 {
                return;
            }
            let samples = self.scratch.get(..frames * self.channels as usize).unwrap_or_default();
            let bytes = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
            if !self.say(SpeakerAct::Samples(bytes)) {
                return;
            }
            self.sent += frames as u64;
        }
    }
}

impl Drop for FarSpeaker {
    fn drop(&mut self) {
        // The browser has forgotten one that is over.
        if lock(&ALL).remove(&self.id).is_some() {
            self.say(SpeakerAct::End);
        }
    }
}

/// Takes what the browser says about an output.
pub(super) fn hear(id: u64, news: SpeakerNews) {
    let shared = {
        let mut all = lock(&ALL);
        if news == SpeakerNews::Ended { all.remove(&id) } else { all.get(&id).cloned() }
    };
    let Some(shared) = shared else { return };
    let mut state = lock(&shared.state);
    match news {
        SpeakerNews::Opened => state.open = true,
        SpeakerNews::Played(frames) => state.played = state.played.max(frames),
        SpeakerNews::Ended => state.over = true,
    }
    drop(state);
    shared.news.notify_all();
}
