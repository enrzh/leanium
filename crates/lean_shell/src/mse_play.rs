//! Plays what script gives a `MediaSource`: the loop of a player whose samples
//! are in a [`Stock`] and may not have come yet, where [`media`](crate::media)
//! has a file. The clock is that of the sound, or one of its own without it.
//! It stops where samples are missing and goes on when they come.
//!
//! What script gives is decoded by `lean_decode`, in fenced processes. If one is
//! lost, or there is none, that is an error of the element.

use std::ops::Bound;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_decode::aac;
use lean_decode::video::{Decoder, Picture};
use lean_js::{MediaFailure, MediaId, MediaReadiness, MediaUpdate};
use lean_sys::aac::Config as Aac;
use lean_sys::audio::Samples;

use crate::far::speaker::Speaker;
use crate::film::{self, Frame};
use crate::media::{Command, Link, FILM_TICK, SOUND, TICK};
use crate::mse::{micros, seconds, Info, Key, Stock, GAP};
use crate::segments::{Config, AUDIO, VIDEO};
use crate::web_audio::Tap;
use crate::webm::{self, Feed};

/// How often the time is told.
const TELL: Duration = Duration::from_millis(100);
/// How often it is told what of a file is here.
const LOOK: Duration = Duration::from_millis(250);
/// Seconds ahead with which it stops, goes on, and has enough.
const STOP: f64 = 0.03;
const GO_ON: f64 = 0.3;
const ENOUGH: f64 = 1.0;
/// Samples that one call decodes, and pictures that wait for their time.
const MAX_STEP: usize = 600;
const MAX_WAITING: usize = 16;
/// Sound may be this far off before it is moved.
const NEAR: i64 = 2000;
/// What the output of the system plays in one piece: its clock has such steps.
const PIECE: f64 = 0.1;

// ----- sound -----

/// Samples of sound from a place on, in order, with silence in small holes.
struct Voice {
    stock: Arc<Stock>,
    after: Bound<Key>,
    config: Arc<Config>,
    decoder: aac::Decoder,
    rate: u32,
    channels: u32,
    /// Where it began, and the frames given out since.
    base: i64,
    given: u64,
    /// Decoded, and how much of it has been given out.
    ready: Vec<i16>,
    used: usize,
    /// There is no decoder for what comes next.
    stuck: bool,
}

fn sound(config: &Config) -> Option<&Aac> {
    match config {
        Config::Audio(config) => Some(config),
        Config::Video(_) => None,
    }
}

impl Voice {
    /// `None` if there is no sound. An error is what cannot be decoded.
    fn open(stock: &Arc<Stock>, at: i64) -> Result<Option<Voice>, ()> {
        let after = stock
            .sound_before(at)
            .map_or(Bound::Unbounded, Bound::Excluded);
        let Some((_, first)) = stock.next(AUDIO, after) else {
            return Ok(None);
        };
        let Some(own) = sound(&first.config) else {
            return Ok(None);
        };
        Ok(Some(Voice {
            stock: stock.clone(),
            after,
            decoder: aac::Decoder::open(own).ok_or(())?,
            rate: own.rate(),
            channels: own.channels(),
            config: first.config.clone(),
            base: at,
            given: 0,
            ready: Vec::new(),
            used: 0,
            stuck: false,
        }))
    }

    /// Whether nothing more can be decoded.
    fn is_lost(&self) -> bool {
        self.stuck || self.decoder.is_lost()
    }

    /// The time of the next frame.
    fn time(&self) -> i64 {
        let gone = self.given as f64 / f64::from(self.rate);
        self.base.saturating_add(micros(gone))
    }

    fn samples(&self, long: i64) -> usize {
        let frames = seconds(long) * f64::from(self.rate);
        (frames as usize).saturating_mul(self.channels as usize)
    }

    /// Decodes more. `false` if there is nothing for now, or if it needs
    /// another output.
    fn refill(&mut self) -> bool {
        self.ready.clear();
        self.used = 0;
        if self.is_lost() {
            return false;
        }
        let Some((key, unit)) = self.stock.next(AUDIO, self.after) else {
            return false;
        };
        if !Arc::ptr_eq(&unit.config, &self.config) {
            let Some(own) = sound(&unit.config) else {
                return false;
            };
            if (own.rate(), own.channels()) != (self.rate, self.channels) {
                return false;
            }
            let Some(decoder) = aac::Decoder::open(own) else {
                self.stuck = true;
                return false;
            };
            (self.decoder, self.config) = (decoder, unit.config.clone());
        }
        let late = unit.shown.saturating_sub(self.time());
        if late > GAP {
            return false;
        }
        if late > NEAR {
            self.ready.resize(self.samples(late), 0);
            return true;
        }
        self.after = Bound::Excluded(key);
        self.decoder.decode(&unit.data, &mut self.ready);
        if self.is_lost() {
            self.ready.clear();
            return false;
        }
        if late < -NEAR {
            self.used = self.samples(late.saturating_neg()).min(self.ready.len());
        }
        true
    }
}

impl Samples for Voice {
    fn channels(&self) -> u32 {
        self.channels
    }

    fn read(&mut self, into: &mut [i16]) -> usize {
        let channels = self.channels.max(1) as usize;
        let room = into.len() - into.len() % channels;
        let mut done = 0;
        while done < room {
            let rest = self.ready.get(self.used..).unwrap_or_default();
            let n = rest.len().min(room - done);
            if n == 0 {
                if !self.refill() {
                    break;
                }
                continue;
            }
            if let Some(to) = into.get_mut(done..done + n) {
                to.copy_from_slice(&rest[..n]);
            }
            done += n;
            self.used += n;
            self.given += (n / channels) as u64;
        }
        done / channels
    }
}

// ----- pictures -----

/// Which picture is due, as in [`film`](crate::film).
struct Screen {
    stock: Arc<Stock>,
    decoder: Option<(Arc<Config>, Decoder)>,
    /// From where on samples are decoded.
    from: Option<Bound<Key>>,
    /// Decoded, by the time they are shown.
    waiting: Vec<(i64, Picture)>,
    /// The time of the picture given out last.
    given: Option<i64>,
    last: i64,
}

impl Screen {
    fn new(stock: Arc<Stock>) -> Screen {
        Screen {
            stock,
            decoder: None,
            from: None,
            waiting: Vec::new(),
            given: None,
            last: 0,
        }
    }

    /// See [`Film::again`](crate::film::Film::again).
    fn again(&mut self) {
        self.given = None;
    }

    /// The picture that is due at `time`, if it is another one than before. An
    /// error is what cannot be decoded at all.
    fn frame_at(&mut self, time: i64) -> Result<Option<Frame>, ()> {
        let Some((start, shown)) = self.stock.picture_before(time) else {
            return Ok(None);
        };
        // The first picture may come a little late.
        let time = time.max(shown);
        let behind = match self.from {
            Some(Bound::Included(key) | Bound::Excluded(key)) => start > key,
            _ => true,
        };
        if time < self.last || behind {
            self.from = Some(Bound::Included(start));
            self.waiting.clear();
        }
        self.last = time;
        for _ in 0..MAX_STEP {
            let from = self.from.unwrap_or(Bound::Included(start));
            let Some((key, unit)) = self.stock.next(VIDEO, from) else {
                break;
            };
            if unit.decoded > time {
                break;
            }
            self.from = Some(Bound::Excluded(key));
            let same = matches!(&self.decoder, Some((own, _)) if Arc::ptr_eq(own, &unit.config));
            if !same {
                let Config::Video(shape) = &*unit.config else {
                    return Err(());
                };
                let size = (shape.width, shape.height);
                let new = film::decoder(&shape.coding, size).ok_or(())?;
                self.decoder = Some((unit.config.clone(), new));
            }
            let Some((_, decoder)) = &mut self.decoder else {
                break;
            };
            if let Some(picture) = decoder.decode(&unit.data) {
                self.waiting.push((unit.shown, picture));
                self.prune(time);
            }
        }
        if self.is_lost() {
            return Err(());
        }
        let due = self.waiting.iter().filter(|w| w.0 <= time);
        let Some((shown, picture)) = due.max_by_key(|w| w.0) else {
            return Ok(None);
        };
        if self.given == Some(*shown) {
            return Ok(None);
        }
        let Some((width, height, pixels)) = picture.rgba() else {
            return if self.is_lost() { Err(()) } else { Ok(None) };
        };
        self.given = Some(*shown);
        Ok(Some(Frame {
            width,
            height,
            pixels,
            at: seconds(*shown),
        }))
    }

    fn is_lost(&self) -> bool {
        self.decoder.as_ref().is_some_and(|d| d.1.is_lost())
    }

    /// Ends the process, for a page that is frozen. The next picture that is
    /// asked for comes from a new one, from a key picture on.
    fn rest(&mut self) {
        if !self.is_lost() {
            (self.decoder, self.from) = (None, None);
            self.waiting.clear();
        }
    }

    /// As the file says, of what is decoded now.
    fn size(&self) -> Option<(u32, u32)> {
        match &*self.decoder.as_ref()?.0 {
            Config::Video(shape) => Some((shape.width, shape.height)),
            Config::Audio(_) => None,
        }
    }

    /// Drops what has been overtaken.
    fn prune(&mut self, time: i64) {
        let due = self.waiting.iter().map(|w| w.0).filter(|&t| t <= time);
        let due = due.max().unwrap_or(i64::MIN);
        self.waiting.retain(|w| w.0 >= due);
        if self.waiting.len() > MAX_WAITING {
            self.waiting.remove(0);
        }
    }
}

// ----- the player -----

struct Show {
    link: Link,
    id: MediaId,
    stock: Arc<Stock>,
    /// Of a file, which nobody else reads.
    feeder: Option<Box<dyn Feed>>,
    /// Where one can go, as told last.
    seekable: Option<(f64, f64)>,
    /// What was last said about the parts of it that are here, and when; and
    /// that nothing is fetched.
    buffered: Vec<(f64, f64)>,
    looked: Option<Instant>,
    idle: bool,
    /// Of a `<video>`.
    screen: Option<Screen>,
    /// Only while it plays with sound.
    output: Option<(Speaker, Voice)>,
    tap: Option<Arc<Tap>>,
    /// The sound has nothing more, or cannot be played: goes on without it.
    mute: bool,
    want: bool,
    suspended: bool,
    ended: bool,
    broken: bool,
    /// Has to wait for samples.
    stalled: bool,
    /// Says so when it is there.
    seeking: bool,
    volume: f64,
    rate: f64,
    keeps_pitch: bool,
    /// Where it is, or where it was when it last began, in seconds.
    at: f64,
    /// When it last began, while it runs.
    since: Option<Instant>,
    /// Frames that the output had played when that last changed.
    mark: (u64, Instant),
    /// Up to where there are samples.
    limit: f64,
    /// What was told last.
    known: Option<(f64, (u32, u32))>,
    ready: MediaReadiness,
    told: Instant,
}

impl Show {
    fn runs(&self) -> bool {
        self.want
            && !self.suspended
            && !self.ended
            && !self.broken
            && !self.stalled
            && !self.seeking
            && self.rate > 0.0
            && self.known.is_some()
    }

    fn tell(&self, update: MediaUpdate) {
        self.link.tell(self.id, update);
    }

    fn position(&mut self) -> f64 {
        let Some(since) = self.since else {
            return self.at;
        };
        let to = match &self.output {
            Some((speaker, voice)) => {
                let played = speaker.played();
                if played != self.mark.0 {
                    self.mark = (played, Instant::now());
                }
                let more = (self.mark.1.elapsed().as_secs_f64() * self.rate).min(PIECE);
                let played = played as f64 / f64::from(voice.rate);
                (self.at + played + more).min(seconds(voice.time()))
            }
            None => self.at + since.elapsed().as_secs_f64() * self.rate,
        };
        to.min(self.limit).max(self.at)
    }

    /// Stops the output where it is; [`step`](Self::step) goes on from there.
    fn halt(&mut self) {
        self.at = self.position();
        (self.output, self.since) = (None, None);
    }

    /// `false` if the sound cannot be decoded.
    fn begin(&mut self, info: &Info) -> bool {
        let heard = info.has_audio && !self.mute && self.volume > 0.0;
        if heard && (self.tap.is_some() || SOUND.load(Ordering::Relaxed)) {
            let Ok(voice) = Voice::open(&self.stock, micros(self.at)) else {
                return false;
            };
            // Without a device the clock stands in.
            self.output = voice.and_then(|mut voice| {
                let mut speaker = Speaker::of_player(self.tap.as_ref(), f64::from(voice.rate), voice.channels)?;
                speaker.set_volume(self.volume);
                speaker.set_rate(self.rate, self.keeps_pitch);
                speaker.fill(&mut voice);
                speaker.start().then_some((speaker, voice))
            });
        }
        let now = Instant::now();
        (self.since, self.mark) = (Some(now), (0, now));
        true
    }

    fn fail(&mut self) {
        self.give_up((MediaFailure::Decode, "the media cannot be decoded"));
    }

    fn give_up(&mut self, (failure, why): webm::Failure) {
        self.halt();
        self.broken = true;
        // Its process ends now, not with the element.
        self.screen = None;
        self.feeder = None;
        self.tell(MediaUpdate::Failed(failure, why.to_owned()));
    }

    /// Has the file read, and tells what of it is here.
    fn feed(&mut self) {
        let at = self.position();
        let sounds = self.stock.info().is_some_and(|i| i.has_audio);
        let kinds = [self.screen.is_some(), sounds];
        let Some(feeder) = self.feeder.as_mut().filter(|_| !self.suspended) else {
            return;
        };
        match feeder.step(&self.stock, micros(at), self.want, kinds) {
            Ok(None) => {}
            Ok(Some(next)) => {
                self.halt();
                self.at = seconds(next);
                if self.known.is_some() && !self.seeking {
                    self.tell(MediaUpdate::Time(self.at));
                }
            }
            Err(failure) => return self.give_up(failure),
        }
        let idle = !self.feeder.as_ref().is_some_and(|f| f.waits());
        if self.known.is_none() {
            return;
        }
        let seekable = self.feeder.as_ref().and_then(|f| f.seekable());
        if self.seekable != seekable {
            self.seekable = seekable;
            self.tell(MediaUpdate::Seekable(seekable.into_iter().collect()));
        }
        if self.idle != idle {
            self.idle = idle;
            self.tell(match idle {
                true => MediaUpdate::Idle,
                false => MediaUpdate::Loading,
            });
        }
        if idle || self.looked.is_none_or(|at| at.elapsed() >= LOOK) {
            self.looked = Some(Instant::now());
            let ranges = webm::buffered(&self.stock);
            if ranges != self.buffered {
                self.buffered.clone_from(&ranges);
                self.tell(MediaUpdate::Buffered(ranges));
            }
        }
    }

    /// Looks at what there is, goes on or stops, and tells what has changed.
    fn step(&mut self) {
        if self.broken {
            return;
        }
        self.feed();
        if self.broken {
            return;
        }
        let Some(info) = self.stock.info() else {
            return;
        };
        let size = info.size.filter(|_| self.screen.is_some());
        match &mut self.known {
            None => {
                let size = size.unwrap_or_default();
                self.known = Some((info.duration, size));
                let duration = info.duration;
                self.tell(MediaUpdate::Metadata { duration, size });
            }
            Some((known, _)) if known.to_bits() != info.duration.to_bits() => {
                *known = info.duration;
                self.tell(MediaUpdate::Duration(info.duration));
            }
            Some(_) => {}
        }
        if !info.ended {
            self.ended = false;
        }

        // How far it can go.
        let mut at = self.position();
        let span = self
            .stock
            .span(micros(at), [self.screen.is_some(), info.has_audio]);
        let finish = seconds(info.finish);
        self.limit = match span {
            Some(i64::MAX) => finish,
            Some(to) => seconds(to),
            None => at,
        };
        let ahead = self.limit - at;
        // There is nothing after it, whether script has said so or not.
        let whole = span == Some(i64::MAX) || self.limit >= info.duration - STOP;
        let ready = match span {
            None => MediaReadiness::Metadata,
            Some(_) if whole && (info.ended || ahead > STOP) => MediaReadiness::EnoughData,
            Some(_) if ahead <= STOP => MediaReadiness::CurrentData,
            // After a stop not at once again.
            Some(_) if self.stalled && ahead < GO_ON => MediaReadiness::CurrentData,
            Some(_) if ahead < ENOUGH && self.ready != MediaReadiness::EnoughData => {
                MediaReadiness::FutureData
            }
            Some(_) => MediaReadiness::EnoughData,
        };
        self.stalled = (ready as u8) < MediaReadiness::FutureData as u8;
        if self.stalled && self.since.is_some() {
            self.halt();
            at = self.at;
        }
        if self.ready != ready {
            self.ready = ready;
            self.tell(MediaUpdate::Ready(ready));
        }
        let here = span.is_some();
        if self.seeking && here {
            self.seeking = false;
            self.tell(MediaUpdate::Seeked(at));
        }

        if self.runs() {
            self.run(&info);
            if self.broken {
                return;
            }
            at = self.position();
        }
        // A frozen page keeps its picture, and has no process for another one.
        if here && !self.suspended {
            self.draw(at);
        }
    }

    fn run(&mut self, info: &Info) {
        if self.since.is_none() {
            if !self.begin(info) {
                return self.fail();
            }
        } else if let Some((speaker, voice)) = &mut self.output {
            speaker.fill(voice);
        }
        if self.output.as_ref().is_some_and(|o| o.1.is_lost()) {
            return self.fail();
        }
        // The output has run dry although there is something ahead: the sound is
        // over before the pictures, or of another kind from here on.
        if self.output.as_ref().is_some_and(|o| o.0.is_empty()) {
            let before = self.at;
            self.halt();
            // Without having got anywhere it would only do so again.
            self.mute = self.at <= before;
            return;
        }
        let at = self.position();
        if info.ended && at >= seconds(info.finish) - 0.001 {
            self.halt();
            self.at = seconds(info.finish);
            self.ended = true;
            self.tell(MediaUpdate::Time(self.at));
            self.tell(MediaUpdate::Ended);
        } else if self.told.elapsed() >= TELL {
            self.told = Instant::now();
            self.tell(MediaUpdate::Time(at));
        }
    }

    /// Puts up the picture that is due.
    fn draw(&mut self, at: f64) {
        let Some(screen) = &mut self.screen else {
            return;
        };
        match screen.frame_at(micros(at)) {
            Ok(Some(frame)) => {
                let size = screen.size();
                self.link.show(frame);
                if let (Some(size), Some((_, known))) = (size, &mut self.known) {
                    if *known != size {
                        *known = size;
                        self.tell(MediaUpdate::Size(size.0, size.1));
                    }
                }
            }
            Ok(None) => {}
            Err(()) => self.fail(),
        }
    }

    fn obey(&mut self, command: Command) {
        match command {
            // Of another kind of player.
            Command::Load(..) => {}
            Command::Fed => self.mute = false,
            Command::Play => self.want = true,
            Command::Pause => {
                self.halt();
                self.want = false;
            }
            Command::Seek(to) => {
                self.halt();
                (self.ended, self.mute, self.seeking) = (false, false, true);
                self.at = to.max(0.0);
                if let Some(screen) = &mut self.screen {
                    screen.again();
                }
                if let Some(feeder) = &mut self.feeder {
                    if let Some((duration, _)) = self.known {
                        self.at = self.at.min(duration);
                    }
                    feeder.seek(micros(self.at));
                }
            }
            Command::Rate(rate, keeps_pitch) => {
                self.halt();
                (self.rate, self.keeps_pitch) = (rate, keeps_pitch);
            }
            Command::Volume(volume) => {
                // Between silence and sound the output comes or goes.
                if (volume > 0.0) != (self.volume > 0.0) {
                    self.halt();
                } else if let Some((speaker, _)) = &mut self.output {
                    speaker.set_volume(volume);
                }
                self.volume = volume;
            }
            Command::Suspend(on) => {
                if on {
                    self.halt();
                    if let Some(screen) = &mut self.screen {
                        screen.rest();
                    }
                }
                self.suspended = on;
            }
            Command::Tap(tap) => {
                self.halt();
                self.tap = Some(tap);
            }
        }
    }
}

/// How a player of a file was left when the file came, see [`play_file`].
pub(crate) struct Left {
    pub want: bool,
    pub suspended: bool,
    pub volume: f64,
    pub rate: f64,
    pub keeps_pitch: bool,
    pub at: f64,
    pub tap: Option<Arc<Tap>>,
}

/// The thread of a player of a `MediaSource`; `shows` for a `<video>`.
pub(crate) fn play(
    commands: &Receiver<Command>,
    link: Link,
    stock: Arc<Stock>,
    shows: bool,
    id: MediaId,
) {
    run(commands, Show::new(link, stock, shows, id));
}

/// Goes on with a file of WebM or a stream, which the feeder reads into the stock.
pub(crate) fn play_file(
    commands: &Receiver<Command>,
    link: Link,
    (mut feeder, stock): (Box<dyn Feed>, Arc<Stock>),
    shows: bool,
    id: MediaId,
    left: &Left,
) {
    if left.at > 0.0 {
        feeder.seek(micros(left.at));
    }
    let mut show = Show::new(link, stock, shows, id);
    show.feeder = Some(feeder);
    (show.want, show.suspended) = (left.want, left.suspended);
    (show.volume, show.at) = (left.volume, left.at);
    (show.rate, show.keeps_pitch) = (left.rate, left.keeps_pitch);
    show.tap.clone_from(&left.tap);
    show.step();
    run(commands, show);
}

impl Show {
    fn new(link: Link, stock: Arc<Stock>, shows: bool, id: MediaId) -> Show {
        let now = Instant::now();
        Show {
            link,
            id,
            screen: shows.then(|| Screen::new(stock.clone())),
            stock,
            feeder: None,
            seekable: None,
            buffered: Vec::new(),
            looked: None,
            idle: false,
            output: None,
            tap: None,
            mute: false,
            want: false,
            suspended: false,
            ended: false,
            broken: false,
            stalled: true,
            seeking: false,
            volume: 1.0,
            rate: 1.0,
            keeps_pitch: true,
            at: 0.0,
            since: None,
            mark: (0, now),
            limit: 0.0,
            known: None,
            ready: MediaReadiness::Metadata,
            told: now,
        }
    }

    /// How long it may be left alone; `None` until there is a command: script
    /// says when it has given more, but nobody says when a file has.
    fn tick(&self) -> Option<Duration> {
        let waits = self.feeder.as_ref().is_some_and(|f| f.waits()) && !self.suspended;
        match (self.runs(), &self.screen) {
            (true, Some(_)) => Some(FILM_TICK),
            (true, None) => Some(TICK),
            (false, _) => waits.then_some(TICK),
        }
    }
}

fn run(commands: &Receiver<Command>, mut show: Show) {
    loop {
        let first = if let Some(tick) = show.tick() {
            match commands.recv_timeout(tick) {
                Ok(command) => Some(command),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        } else {
            match commands.recv() {
                Ok(command) => Some(command),
                Err(_) => return,
            }
        };
        for command in first.into_iter().chain(commands.try_iter()) {
            show.obey(command);
        }
        show.step();
    }
}

/// These need the program `leanium-decode`: `cargo build -p lean_decode` first.
#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use lean_js::{SourceAnswer, SourceOrder};

    const BOTH: &[u8] = include_bytes!("../tests/data/both-frag.mp4");

    fn stock() -> Arc<Stock> {
        let stock = Arc::<Stock>::default();
        let mime = "video/mp4; codecs=\"avc1.4d400a,mp4a.40.2\"";
        let answer = stock.order(SourceOrder::Add(mime.into()));
        let SourceAnswer::Buffer(buffer) = answer else {
            panic!("{answer:?}")
        };
        let bytes = BOTH.to_vec();
        let at = 0.0;
        stock.order(SourceOrder::Append { buffer, bytes, at });
        stock
    }

    #[test]
    fn pictures_by_time() {
        let mut screen = Screen::new(stock());
        let first = screen.frame_at(0).unwrap().unwrap();
        assert_eq!((first.width, first.height), (64, 32));
        assert!(
            first.pixels[0] > 200 && first.pixels[1] < 60,
            "it is not red"
        );
        assert!(screen.frame_at(0).unwrap().is_none(), "the same once more");
        screen.again();
        assert!(screen.frame_at(0).unwrap().is_some() && screen.frame_at(0).unwrap().is_none());
        // On, far on, and back.
        for at in [120_000, 720_000, 200_000] {
            assert!(screen.frame_at(at).unwrap().is_some(), "{at}");
            assert_eq!(screen.given, Some(at));
        }
        assert_eq!(screen.size(), Some((64, 32)));
    }

    #[test]
    fn pictures_go_on_after_a_rest() {
        let mut screen = Screen::new(stock());
        assert!(screen.frame_at(720_000).unwrap().is_some());
        screen.rest();
        assert!(screen.decoder.is_none() && screen.waiting.is_empty() && !screen.is_lost());
        assert!(
            screen.frame_at(720_000).unwrap().is_none(),
            "the same once more"
        );
        assert!(screen.decoder.is_some());
        assert!(screen.frame_at(760_000).unwrap().is_some());
        assert_eq!(screen.given, Some(760_000));
    }

    #[test]
    fn a_lost_decoder_is_an_error() {
        let end = |process: Option<u32>| {
            let process = process.unwrap().to_string();
            assert!(std::process::Command::new("/bin/kill")
                .args(["-9", &process])
                .status()
                .unwrap()
                .success());
        };
        let mut screen = Screen::new(stock());
        assert!(screen.frame_at(0).unwrap().is_some());
        end(screen.decoder.as_ref().unwrap().1.process());
        assert!(screen.frame_at(720_000).is_err());
        let mut voice = Voice::open(&stock(), 0).unwrap().unwrap();
        let mut out = vec![0; 4096];
        assert!(voice.read(&mut out) > 0 && !voice.is_lost());
        end(voice.decoder.process());
        // Something may be left of the packet before.
        while voice.read(&mut out) > 0 {}
        assert!(voice.is_lost());
    }

    /// A tone in Opus, from the start and from the middle: as much as there is,
    /// and never silent on the way.
    #[test]
    fn sound_of_webm() {
        let webm: &[u8] = include_bytes!("../tests/data/red.webm");
        let stock = Arc::new(Stock::of_file(crate::matroska::Use::Sound, false));
        stock.feed(webm.to_vec(), 0.0);
        stock.order(SourceOrder::Ended(true));
        for (at, least) in [(0, 47_000), (500_000, 23_000)] {
            let mut voice = Voice::open(&stock, at).unwrap().unwrap();
            assert_eq!((voice.rate, voice.channels), (48_000, 1));
            let mut out = vec![0; 60_000];
            let n = voice.read(&mut out);
            assert!((least..least + 2000).contains(&n), "{n}");
            let loud = |part: &[i16]| part.iter().any(|s| s.unsigned_abs() > 1000);
            assert!(out[2000..n - 1500].chunks(480).all(loud));
        }
    }

    #[test]
    fn sound_from_any_place() {
        for at in [0, 10_000, 300_000] {
            let mut voice = Voice::open(&stock(), at).unwrap().unwrap();
            let mut out = vec![0; 4096];
            assert_eq!(voice.read(&mut out), 4096);
            // A sine is not silent.
            assert!(out[3000..].iter().any(|&s| s.unsigned_abs() > 500), "{at}");
            let mut frames = 4096;
            loop {
                match voice.read(&mut out) {
                    0 => break,
                    n => frames += n,
                }
            }
            // One packet, a hole up to 80 ms, and 35 packets: nothing twice.
            let all = 3528 + 35 * 1024 - at as usize * 441 / 10_000;
            assert!(frames.abs_diff(all) < 200, "{at}: {frames} of {all}");
        }
    }
}
