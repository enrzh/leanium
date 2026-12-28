//! Plays the tracks of a `MediaStream`: the loop of a player that has no file and no clock but
//! shows and says what comes at once. It sleeps while nothing does. Sound goes past it, from
//! the thread that brings it to a [`Loud`], or to Web Audio.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use lean_js::{MediaId, MediaReadiness, MediaUpdate};
use lean_sys::capture::Picture;

use crate::far::studio::Loud;
use crate::film::Frame;
use crate::media::{Command, Link, SOUND};
use crate::tracks::{number, Sink, Track};
use crate::web_audio::Tap;

/// How often the time is told.
const TELL: Duration = Duration::from_millis(250);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What a player plays now.
#[derive(Default)]
pub(crate) struct Live {
    state: Mutex<State>,
    /// The thread has been woken and has not looked yet.
    is_told: AtomicBool,
}

#[derive(Default)]
struct State {
    tracks: Vec<(u64, Arc<Track>)>,
    picture: Option<Arc<Picture>>,
    /// Of the film that is shown: the first one there is.
    film: Option<u64>,
    /// For each track that is heard, while it plays.
    lines: BTreeMap<u64, Arc<Loud>>,
    playing: bool,
    volume: f32,
    tap: Option<Arc<Tap>>,
    thread: Option<Sender<Command>>,
}

/// The sink of a player. It does not hold it: the player holds its tracks.
struct ToLive(std::sync::Weak<Live>);

impl Sink for ToLive {
    fn sound(&self, track: u64, samples: &Arc<[f32]>) {
        let Some(live) = self.0.upgrade() else { return };
        let (line, volume) = {
            let state = lock(&live.state);
            if !state.playing {
                return;
            }
            if let Some(tap) = &state.tap {
                // Serialize writes with clearing the tap on pause.
                return tap.put_at(samples, state.volume);
            }
            (state.lines.get(&track).cloned(), state.volume)
        };
        if let Some(line) = line {
            line.put(samples, volume);
        }
    }

    fn picture(&self, track: u64, picture: &Arc<Picture>) {
        let Some(live) = self.0.upgrade() else { return };
        {
            let mut state = lock(&live.state);
            if state.film != Some(track) {
                return;
            }
            state.picture = Some(picture.clone());
        }
        live.wake();
    }

    fn over(&self, _: u64) {
        if let Some(live) = self.0.upgrade() {
            live.wake();
        }
    }
}

impl Live {
    fn playing(&self, on: bool) {
        let mut state = lock(&self.state);
        state.playing = on;
        if let Some(tap) = state.tap.as_ref().filter(|_| !on) {
            tap.clear();
        }
    }

    fn wake(&self) {
        if !self.is_told.swap(true, Ordering::AcqRel) {
            let thread = lock(&self.state).thread.clone();
            if let Some(thread) = thread {
                let _ = thread.send(Command::Fed);
            }
        }
    }

    /// Plays these from now on.
    pub fn set(self: &Arc<Self>, tracks: Vec<Arc<Track>>) {
        let (gone, new) = {
            let mut state = lock(&self.state);
            let gone: Vec<(u64, Arc<Track>)> = state.tracks.extract_if(.., |old| !tracks.iter().any(|t| t.number == old.1.number)).collect();
            let known: Vec<u64> = state.tracks.iter().map(|t| t.1.number).collect();
            let new: Vec<(u64, Arc<Track>)> = tracks.into_iter().filter(|t| !known.contains(&t.number)).map(|t| (number(), t)).collect();
            state.tracks.extend(new.iter().cloned());
            state.film = state.tracks.iter().find(|t| !t.1.is_sound && !t.1.is_over()).map(|t| t.1.number);
            (gone, new)
        };
        gone.iter().for_each(|(key, track)| track.detach(*key));
        new.iter().for_each(|(key, track)| track.attach(*key, Arc::new(ToLive(Arc::downgrade(self)))));
        self.wake();
    }

    /// Its thread is there.
    pub fn attach(&self, thread: Sender<Command>) {
        lock(&self.state).thread = Some(thread);
        self.is_told.store(false, Ordering::Release);
        self.wake();
    }

    /// Its player is gone: the thread ends, and its tracks are left.
    pub fn end(self: &Arc<Self>) {
        self.playing(false);
        self.set(Vec::new());
        lock(&self.state).thread = None;
    }

    /// Has a line for each track that is to be heard, or for none. May wait for the system.
    fn listen(&self, on: bool) {
        let wanted: Vec<u64> = {
            let state = lock(&self.state);
            let on = on && state.volume > 0.0 && state.tap.is_none();
            state.tracks.iter().filter(|t| on && t.1.is_sound && !t.1.is_over()).map(|t| t.1.number).collect()
        };
        let missing: Vec<u64> = {
            let state = lock(&self.state);
            wanted.iter().copied().filter(|n| !state.lines.contains_key(n)).collect()
        };
        let made: Vec<(u64, Arc<Loud>)> = missing.into_iter().map(|n| (n, Arc::new(Loud::open()))).collect();
        let old: Vec<(u64, Arc<Loud>)> = {
            let mut state = lock(&self.state);
            state.lines.extend(made);
            state.lines.extract_if(.., |n, _| !wanted.contains(n)).collect()
        };
        // Not under the lock: the last one turns the output off.
        drop(old);
    }
}

/// Plays until the document drops the other end of the commands.
pub(crate) fn play(commands: &Receiver<Command>, link: &Link, live: &Arc<Live>, film: bool, id: MediaId) {
    let tell = |update| link.tell(id, update);
    let (mut wants, mut suspended, mut ended) = (false, false, false);
    let mut size: Option<(u32, u32)> = None;
    let mut waits: Option<Arc<Picture>> = None;
    // Where it is, and since when it goes on from there.
    let (mut at, mut since) = (0.0, None::<Instant>);
    let mut told = Instant::now();
    let place = |at: f64, since: Option<Instant>| at + since.map_or(0.0, |s| s.elapsed().as_secs_f64());
    lock(&live.state).volume = 1.0;
    loop {
        let command = if since.is_some() {
            match commands.recv_timeout(TELL.saturating_sub(told.elapsed())) {
                Ok(command) => command,
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {
                    told = Instant::now();
                    tell(MediaUpdate::Time(place(at, since)));
                    continue;
                }
            }
        } else {
            let Ok(command) = commands.recv() else { break };
            command
        };
        match command {
            Command::Fed => live.is_told.store(false, Ordering::Release),
            Command::Play => wants = true,
            Command::Pause => wants = false,
            // There is only now.
            Command::Seek(_) => tell(MediaUpdate::Seeked(place(at, since))),
            Command::Volume(volume) => lock(&live.state).volume = volume.clamp(0.0, 1.0) as f32,
            Command::Suspend(on) => suspended = on,
            Command::Tap(tap) => lock(&live.state).tap = Some(tap),
            Command::Load(..) | Command::Rate(..) => {}
        }
        let (has_tracks, has_film, is_over) = {
            let mut state = lock(&live.state);
            let alive = |t: &&(u64, Arc<Track>)| !t.1.is_over();
            state.film = state.tracks.iter().filter(alive).find(|t| !t.1.is_sound).map(|t| t.1.number);
            if let Some(picture) = state.picture.take().filter(|_| film) {
                waits = Some(picture);
            }
            (!state.tracks.is_empty(), film && state.film.is_some(), state.tracks.iter().filter(alive).count() == 0)
        };
        if size.is_none() && has_tracks && (!has_film || waits.is_some()) {
            let known = waits.as_ref().map_or((0, 0), |p| (p.width, p.height));
            size = Some(known);
            tell(MediaUpdate::Metadata { duration: f64::INFINITY, size: known });
            tell(MediaUpdate::Ready(MediaReadiness::EnoughData));
            tell(MediaUpdate::Seekable(Vec::new()));
        }
        let plays = wants && !suspended && !is_over && size.is_some();
        if plays != since.is_some() {
            at = place(at, since);
            since = plays.then(Instant::now);
            live.playing(plays);
        }
        if SOUND.load(Ordering::Relaxed) {
            live.listen(plays);
        }
        // Before it plays only the first one is shown.
        let is_first = size == Some((0, 0)) || at == 0.0 && since.is_none();
        if let Some(picture) = waits.take_if(|_| size.is_some() && (plays || is_first)) {
            let now = (picture.width, picture.height);
            if size != Some(now) {
                size = Some(now);
                tell(MediaUpdate::Size(now.0, now.1));
            }
            let (width, height) = now;
            // The only one, mostly.
            let pixels = Arc::try_unwrap(picture).map_or_else(|p| p.pixels.clone(), |p| p.pixels);
            link.show(Frame { width, height, pixels, at: place(at, since) });
        }
        if plays && told.elapsed() >= TELL {
            told = Instant::now();
            tell(MediaUpdate::Time(place(at, since)));
        }
        if ended != is_over && size.is_some() {
            ended = is_over;
            if is_over {
                tell(MediaUpdate::Time(at));
                tell(MediaUpdate::Ended);
            }
        }
    }
    live.end();
    live.listen(false);
}

#[cfg(test)]
mod tests {
    use super::*;
    use lean_js::AudioTap;

    #[test]
    fn paused_live_audio_drops_old_and_incoming_samples() {
        let live = Arc::<Live>::default();
        let tap = Arc::<Tap>::default();
        lock(&live.state).tap = Some(tap.clone());
        let sink = ToLive(Arc::downgrade(&live));
        let samples: Arc<[f32]> = vec![1.0; 128].into();
        live.playing(true);
        sink.sound(1, &samples);
        assert!(tap.plays());
        live.playing(false);
        assert!(!tap.plays());
        sink.sound(1, &samples);
        live.playing(true);
        assert!(!tap.plays());
    }
}
