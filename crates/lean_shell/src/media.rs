//! The players of `<audio>`, `<video>` and `new Audio()`: `lean_js` says what
//! is wanted, this fetches the file through the gate of every sub-resource and
//! one thread for the whole process decodes and plays it with `lean_sys`.
//! Neither the thread nor the decoders of the system exist before the first
//! player. No player of the system ever gets a URL.
//!
//! A file is held as a whole, up to [`MAX_FILE`]; large ones come in ranges of
//! [`PIECE`] bytes, each with its own time limit. The frames of a film
//! ([`film`](crate::film)) wait in one place per player, where a newer one
//! takes that of an older one.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use lean_dom::NodeId;
use lean_js::{
    MediaFailure, MediaId, MediaPreload, MediaReadiness, MediaRequest, MediaSupport, MediaUpdate,
};
use lean_net::{CancelHandle, Client};
use lean_style::Url;
use lean_sys::audio::{Decoder, Speaker};

use crate::film::{Film, Frame};
use crate::held::{Held, Room};
use crate::script_host::Bell;
use crate::security::{
    stream_subresource, Carriage, Credentials, Destination, PageSecurity, Part, RequestMode,
    SubresourceRequest,
};

/// Players that a document has at once.
const MAX_PLAYERS: usize = 32;
/// Bytes of one file, and of those that all players hold together.
const MAX_FILE: usize = 128 << 20;
const MAX_HELD: usize = 256 << 20;
/// What one request asks for.
const PIECE: usize = 8 << 20;
/// How long a piece of a file may take.
const TIMEOUT: Duration = Duration::from_secs(120);
/// A captured page is not finished while a file is on its way or a sound has
/// just begun, but no longer than this.
const PATIENCE: Duration = Duration::from_millis(1500);
/// How often the player thread looks after what plays, and tells the time.
const TICK: Duration = Duration::from_millis(30);
const FILM_TICK: Duration = Duration::from_millis(12);
const TELL: Duration = Duration::from_millis(250);

/// What the files of all players take, also while they are on their way.
static HELD: Room = Room::new(MAX_HELD);

static SOUND: AtomicBool = AtomicBool::new(false);

/// Lets pages be heard from now on. Without it a clock stands in for the output
/// of the system, as is right for the headless binary and for tests.
pub fn use_sound() {
    SOUND.store(true, Ordering::Relaxed);
}

/// What `canPlayType` says: the same on every machine.
pub(crate) fn can_play_type(mime: &str) -> MediaSupport {
    if !cfg!(target_os = "macos") {
        return MediaSupport::No;
    }
    let mut parts = mime.split(';');
    let essence = parts.next().unwrap_or("").trim().to_ascii_lowercase();
    let codecs = parts
        .filter_map(|p| p.split_once('='))
        .find(|(name, _)| name.trim().eq_ignore_ascii_case("codecs"))
        .map(|(_, value)| value.trim().trim_matches('"').to_ascii_lowercase());
    let allowed: &[&str] = match essence.as_str() {
        "audio/mpeg" | "audio/mp3" => &["mp3"],
        "audio/mp4" | "audio/x-m4a" | "audio/m4a" => {
            &["mp4a.40.2", "mp4a.40.5", "mp4a.40.29", "mp4a.67"]
        }
        "audio/aac" => &["mp4a.40.2", "mp4a.40.5", "mp4a.40.29"],
        "audio/wav" | "audio/wave" | "audio/x-wav" => &["1"],
        "audio/flac" | "audio/x-flac" => &["flac"],
        // And H.264, see below.
        "video/mp4" | "video/x-m4v" => &["mp4a.40.2", "mp4a.40.5", "mp4a.40.29"],
        _ => return MediaSupport::No,
    };
    match codecs {
        None if essence == "audio/mpeg" => MediaSupport::Probably,
        None => MediaSupport::Maybe,
        Some(list)
            if list.split(',').all(|c| {
                let c = c.trim();
                let h264 = c.starts_with("avc1.") || c.starts_with("avc3.");
                allowed.contains(&c) || h264 && essence.starts_with("video/")
            }) =>
        {
            MediaSupport::Probably
        }
        Some(_) => MediaSupport::No,
    }
}

/// What script wants done, in order.
pub(crate) enum MediaOrder {
    /// And whether it is a `<video>`.
    Open(MediaRequest, bool),
    Play(MediaId),
    Pause(MediaId),
    Seek(MediaId, f64),
    Rate(MediaId, f64, bool),
    Volume(MediaId, f64),
    Close(MediaId),
}

type News = (MediaId, MediaUpdate);

/// Where the thread tells what has happened.
#[derive(Clone)]
struct Link {
    news: Sender<News>,
    bell: Bell,
    /// The newest frame that the page has not taken.
    frame: Arc<Mutex<Option<Frame>>>,
}

impl Link {
    fn show(&self, frame: Frame) {
        let mut slot = self.frame.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.replace(frame).is_none() {
            self.bell.ring();
        }
    }

    fn tell(&self, id: MediaId, update: MediaUpdate) {
        if self.news.send((id, update)).is_ok() {
            self.bell.ring();
        }
    }
}

enum Command {
    Open(MediaId, Link, bool),
    Loaded(MediaId, Result<(Vec<u8>, Held), String>),
    Play(MediaId),
    Pause(MediaId),
    Seek(MediaId, f64),
    Rate(MediaId, f64, bool),
    Volume(MediaId, f64),
    Suspend(MediaId, bool),
    Close(MediaId),
}

/// The way to the player thread, which the first command starts.
fn send(command: Command) {
    static THREAD: OnceLock<Option<Sender<Command>>> = OnceLock::new();
    let thread = THREAD.get_or_init(|| {
        let (tx, rx) = channel();
        let spawned = std::thread::Builder::new()
            .name("media".into())
            .spawn(move || play(&rx));
        spawned.ok().map(|_| tx)
    });
    if let Some(thread) = thread {
        let _ = thread.send(command);
    }
}

// ----- the side of a document -----

/// Where the content of a player comes from, until it is asked for.
enum Source {
    Bytes(Vec<u8>, Held),
    Web(Box<SubresourceRequest>),
    Refused,
}

struct Own {
    source: Option<(Source, Arc<Client>, Arc<PageSecurity>)>,
    cancel: CancelHandle,
    /// Since when the file is on its way.
    loading: Option<Instant>,
    /// Since when script has wanted it to play.
    playing: Option<Instant>,
    audible: bool,
    ended: bool,
    element: NodeId,
    frame: Arc<Mutex<Option<Frame>>>,
}

/// The players of a document. Dropping it ends them all.
#[derive(Default)]
pub(crate) struct PageMedia {
    players: HashMap<MediaId, Own>,
    /// Made with the first player.
    link: Option<(Sender<News>, Receiver<News>)>,
}

impl PageMedia {
    /// Does what script has asked for.
    pub fn obey(
        &mut self,
        order: MediaOrder,
        client: &Arc<Client>,
        page: &Arc<PageSecurity>,
        bell: &Bell,
    ) {
        match order {
            MediaOrder::Open(request, film) => self.open(request, film, client, page, bell),
            MediaOrder::Play(id) => {
                let Some(own) = self.players.get_mut(&id) else {
                    return;
                };
                own.playing = Some(Instant::now());
                load(id, own);
                send(Command::Play(id));
            }
            MediaOrder::Pause(id) => {
                let Some(own) = self.players.get_mut(&id) else {
                    return;
                };
                own.playing = None;
                send(Command::Pause(id));
            }
            MediaOrder::Seek(id, to) => {
                let Some(own) = self.players.get_mut(&id) else {
                    return;
                };
                own.ended = false;
                send(Command::Seek(id, to));
            }
            MediaOrder::Rate(id, rate, pitch) => send(Command::Rate(id, rate, pitch)),
            MediaOrder::Volume(id, volume) => {
                let Some(own) = self.players.get_mut(&id) else {
                    return;
                };
                own.audible = volume > 0.0;
                send(Command::Volume(id, volume));
            }
            MediaOrder::Close(id) => {
                if let Some(own) = self.players.remove(&id) {
                    own.cancel.cancel();
                    send(Command::Close(id));
                }
            }
        }
    }

    fn open(
        &mut self,
        request: MediaRequest,
        film: bool,
        client: &Arc<Client>,
        page: &Arc<PageSecurity>,
        bell: &Bell,
    ) {
        let (news, _) = self.link.get_or_insert_with(channel);
        let link = Link {
            news: news.clone(),
            bell: bell.clone(),
            frame: Arc::default(),
        };
        let id = request.id;
        if self.players.len() >= MAX_PLAYERS {
            let why = "there are too many players".to_owned();
            return link.tell(id, MediaUpdate::Failed(MediaFailure::NotSupported, why));
        }
        let url = Url::parse(&request.url).ok();
        let source = match (request.blob, url) {
            (Some(blob), url) => {
                // One that is forbidden is as if it were broken.
                let mut held = HELD.share();
                if url.is_none_or(|u| page.allows_media(&u))
                    && blob.bytes.len() <= MAX_FILE
                    && held.grow_to(blob.bytes.len())
                {
                    Source::Bytes(blob.bytes, held)
                } else {
                    Source::Refused
                }
            }
            (None, Some(url)) => {
                let mut wanted = SubresourceRequest::new(url, Destination::Media);
                if let Some(value) = &request.cross_origin {
                    wanted.mode = RequestMode::Cors;
                    wanted.credentials = if value.trim().eq_ignore_ascii_case("use-credentials") {
                        Credentials::Include
                    } else {
                        Credentials::SameOrigin
                    };
                }
                wanted.parser_inserted = false;
                wanted.accept = match film {
                    true => "video/*;q=0.9,audio/*;q=0.6,*/*;q=0.5",
                    false => "audio/*;q=0.9,*/*;q=0.5",
                };
                Source::Web(Box::new(wanted))
            }
            (None, None) => Source::Refused,
        };
        let mut own = Own {
            source: Some((source, client.clone(), page.clone())),
            cancel: CancelHandle::default(),
            loading: None,
            playing: None,
            audible: true,
            ended: false,
            element: request.element,
            frame: link.frame.clone(),
        };
        send(Command::Open(id, link, film));
        if request.preload != MediaPreload::None {
            load(id, &mut own);
        }
        self.players.insert(id, own);
    }

    /// What has happened since the last call.
    pub fn read(&mut self) -> Vec<News> {
        let Some((_, news)) = &self.link else {
            return Vec::new();
        };
        let news: Vec<News> = news.try_iter().take(256).collect();
        for (id, update) in &news {
            let Some(own) = self.players.get_mut(id) else {
                continue;
            };
            match update {
                MediaUpdate::Metadata { .. } => own.loading = None,
                MediaUpdate::Ended => own.ended = true,
                MediaUpdate::Failed(..) => (own.loading, own.playing) = (None, None),
                _ => {}
            }
        }
        news
    }

    /// The frames that have come since the last call.
    pub fn frames(&mut self) -> Vec<(NodeId, MediaId, Frame)> {
        let take = |(&id, own): (&MediaId, &Own)| {
            let frame = own
                .frame
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()?;
            Some((own.element, id, frame))
        };
        self.players.iter().filter_map(take).collect()
    }

    /// Whether there may be anything to read.
    pub fn expects(&self) -> bool {
        !self.players.is_empty()
    }

    /// Whether a file is on its way or something plays.
    pub fn is_busy(&self) -> bool {
        self.players
            .values()
            .any(|o| o.loading.is_some() || o.playing.is_some() && !o.ended)
    }

    /// Whether a captured page is not finished because of a player.
    pub fn awaited(&self) -> bool {
        let recent = |at: Option<Instant>| at.is_some_and(|at| at.elapsed() < PATIENCE);
        self.players
            .values()
            .any(|o| recent(o.loading) || recent(o.playing) && !o.ended)
    }

    /// Whether something is to be heard: such a page is not frozen or dropped.
    /// One that plays without sound is.
    pub fn is_heard(&self) -> bool {
        self.players
            .values()
            .any(|o| o.playing.is_some() && o.audible && !o.ended)
    }

    /// Stops all that plays while the page is frozen, or lets it go on.
    pub fn suspend(&mut self, on: bool) {
        for &id in self.players.keys() {
            send(Command::Suspend(id, on));
        }
    }
}

impl Drop for PageMedia {
    fn drop(&mut self) {
        for (id, own) in self.players.drain() {
            own.cancel.cancel();
            send(Command::Close(id));
        }
    }
}

/// Sends for the file of a player, once.
fn load(id: MediaId, own: &mut Own) {
    let Some((source, client, page)) = own.source.take() else {
        return;
    };
    own.loading = Some(Instant::now());
    match source {
        Source::Bytes(bytes, held) => send(Command::Loaded(id, Ok((bytes, held)))),
        Source::Refused => send(Command::Loaded(id, Err("the source is not allowed".into()))),
        Source::Web(request) => {
            let cancel = own.cancel.clone();
            let spawned = std::thread::Builder::new()
                .name("audio fetch".into())
                .spawn(lean_sys::same_job(move || {
                    send(Command::Loaded(id, fetch(&client, &page, &request, cancel)));
                }));
            if spawned.is_err() {
                send(Command::Loaded(id, Err("no thread".into())));
            }
        }
    }
}

fn fetch(
    client: &Client,
    page: &PageSecurity,
    request: &SubresourceRequest,
    cancel: CancelHandle,
) -> Result<(Vec<u8>, Held), String> {
    let (mut body, mut held) = (Vec::new(), HELD.share());
    let into = (&mut body, &mut held);
    let first = piece(client, page, request, &cancel, 0, PIECE - 1, into)?;
    // An empty file has no first byte to give.
    if first.status == 416 {
        body.clear();
        let into = (&mut body, &mut held);
        let all = piece(client, page, request, &cancel, 0, usize::MAX, into)?;
        return match all.status {
            200..=299 => Ok((body, held)),
            status => Err(format!("HTTP status {status}")),
        };
    }
    match first.status {
        206 => {}
        // The server has no ranges and sends all of it.
        200..=299 => return Ok((body, held)),
        status => return Err(format!("HTTP status {status}")),
    }
    let total = match first.range {
        Some((0, last, Some(total))) if usize::try_from(last).ok() == body.len().checked_sub(1) => {
            usize::try_from(total).unwrap_or(usize::MAX)
        }
        _ => return Err("the server sent another range".into()),
    };
    if total > MAX_FILE {
        return Err("the file is too large".into());
    }
    if !held.grow_to(total) {
        return Err("there is too much media".into());
    }
    body.try_reserve_exact(total.saturating_sub(body.len()))
        .map_err(|_| "no memory".to_owned())?;
    while body.len() < total {
        let from = body.len();
        let to = from.saturating_add(PIECE - 1).min(total - 1);
        let into = (&mut body, &mut held);
        let next = piece(client, page, request, &cancel, from, to, into)?;
        // Every piece is of the same file from the same place.
        let same = next.status == 206
            && next.url == first.url
            && next.validator == first.validator
            && next.range == Some((from as u64, to as u64, Some(total as u64)))
            && body.len() == to + 1;
        if !same {
            return Err("the file has changed on its way".into());
        }
    }
    Ok((body, held))
}

/// What the head of an answer says.
#[derive(Default)]
struct Head {
    status: u16,
    url: String,
    /// `ETag`, or else `Last-Modified`.
    validator: Option<String>,
    range: Option<(u64, u64, Option<u64>)>,
}

/// Asks for the bytes `from` to `to`, both included (all of them with
/// `usize::MAX`), and appends what comes to `body`.
fn piece(
    client: &Client,
    page: &PageSecurity,
    request: &SubresourceRequest,
    cancel: &CancelHandle,
    from: usize,
    to: usize,
    (body, held): (&mut Vec<u8>, &mut Held),
) -> Result<Head, String> {
    let mut request = request.clone();
    if to != usize::MAX {
        request
            .headers
            .push(("Range".into(), format!("bytes={from}-{to}")));
    }
    let how = Carriage {
        cancel: cancel.clone(),
        ..Carriage::default()
    };
    let (mut head, mut over) = (Head::default(), false);
    let mut take = |bytes: &[u8], body: &mut Vec<u8>| {
        over |= bytes.len() > MAX_FILE.saturating_sub(body.len())
            || !held.grow_to(body.len().saturating_add(bytes.len()))
            || body.try_reserve(bytes.len()).is_err();
        if !over {
            body.extend_from_slice(bytes);
        }
        !over
    };
    stream_subresource(
        client,
        page,
        &request,
        (TIMEOUT, MAX_FILE),
        &how,
        &mut |part| match part {
            Part::Head(answer) => {
                // The page never reads these bytes, so opaque ones can be played.
                let response = answer.into_internal();
                head = Head {
                    status: response.status,
                    url: response.final_url.clone(),
                    validator: response
                        .header("etag")
                        .or_else(|| response.header("last-modified"))
                        .map(str::to_owned),
                    range: response.header("content-range").and_then(content_range),
                };
                (200..300).contains(&head.status) && take(&response.body, body)
            }
            Part::Data(data) => take(data, body),
        },
    )?;
    if over {
        return Err("the file is too large".into());
    }
    Ok(head)
}

/// `bytes 5-9/10` as (first, last, total).
fn content_range(v: &str) -> Option<(u64, u64, Option<u64>)> {
    let (range, total) = v.trim().strip_prefix("bytes ")?.split_once('/')?;
    let (first, last) = range.trim().split_once('-')?;
    let (first, last) = (first.trim().parse().ok()?, last.trim().parse().ok()?);
    let total = match total.trim() {
        "*" => None,
        t => Some(t.parse().ok()?),
    };
    Some((first, last, total))
}

// ----- the player thread -----

struct Player {
    link: Link,
    clip: Option<Decoder>,
    film: Option<Film>,
    /// Of a `<video>`.
    shows: bool,
    /// The sound has ended before the film.
    tail: bool,
    /// Only while it plays with sound.
    speaker: Option<Speaker>,
    /// The room of the file, as long as the decoders have it.
    _held: Option<Held>,
    want: bool,
    suspended: bool,
    ended: bool,
    volume: f64,
    rate: f64,
    keeps_pitch: bool,
    /// Where it is, or where it was when it last began.
    at: f64,
    /// When it last began, while it runs.
    since: Option<Instant>,
    told: Instant,
}

impl Player {
    fn new(link: Link, shows: bool) -> Player {
        Player {
            link,
            clip: None,
            film: None,
            shows,
            tail: false,
            speaker: None,
            _held: None,
            want: false,
            suspended: false,
            ended: false,
            volume: 1.0,
            rate: 1.0,
            keeps_pitch: true,
            at: 0.0,
            since: None,
            told: Instant::now(),
        }
    }

    fn sound_duration(&self) -> f64 {
        self.clip
            .as_ref()
            .map_or(0.0, |c| c.frames() as f64 / c.rate())
    }

    fn duration(&self) -> f64 {
        let film = self.film.as_ref().map_or(0.0, Film::duration);
        self.sound_duration().max(film)
    }

    fn has_content(&self) -> bool {
        self.clip.is_some() || self.film.is_some()
    }

    /// Puts up the picture that is due.
    fn draw(&mut self) {
        let at = self.position();
        // The end shows the last picture.
        if let Some(frame) = self.film.as_mut().and_then(|film| film.frame_at(at)) {
            self.link.show(frame);
        }
    }

    /// Whether a picture that is due is still being decoded.
    fn catches_up(&self) -> bool {
        !self.suspended && self.film.as_ref().is_some_and(Film::behind)
    }

    fn runs(&self) -> bool {
        self.want && !self.suspended && !self.ended && self.rate > 0.0 && self.has_content()
    }

    fn position(&self) -> f64 {
        let Some(since) = self.since else {
            return self.at;
        };
        let gone = match (&self.speaker, &self.clip) {
            (Some(speaker), Some(clip)) => speaker.played() as f64 / clip.rate(),
            _ => since.elapsed().as_secs_f64() * self.rate,
        };
        (self.at + gone).min(self.duration())
    }

    /// Stops the output where it is. The next [`step`](Self::step) goes on
    /// from there if it still runs.
    fn halt(&mut self) {
        self.at = self.position();
        self.speaker = None;
        self.since = None;
    }

    fn begin(&mut self) {
        let sound = self.volume > 0.0 && !self.tail && SOUND.load(Ordering::Relaxed);
        if let Some(clip) = self.clip.as_mut().filter(|_| sound) {
            // Without a device the clock stands in.
            self.speaker = Speaker::open(clip.rate(), clip.channels()).and_then(|mut speaker| {
                clip.seek((self.at * clip.rate()) as u64);
                speaker.set_volume(self.volume);
                speaker.set_rate(self.rate, self.keeps_pitch);
                speaker.fill(clip);
                speaker.start().then_some(speaker)
            });
        }
        self.since = Some(Instant::now());
        self.told = Instant::now();
    }

    fn step(&mut self, id: MediaId) {
        if !self.runs() {
            // Also of one that stands still, after a seek.
            if self.catches_up() {
                self.draw();
            }
            return;
        }
        if self.since.is_none() {
            self.begin();
        } else if let (Some(speaker), Some(clip)) = (&mut self.speaker, &mut self.clip) {
            speaker.fill(clip);
        }
        let mut done = match &self.speaker {
            Some(speaker) => speaker.is_empty(),
            None => self.position() >= self.duration(),
        };
        // A film that is longer than its sound goes on by the clock.
        let longer = self
            .film
            .as_ref()
            .is_some_and(|f| f.duration() > self.position() + 0.1);
        if done && self.speaker.is_some() && longer {
            self.halt();
            self.tail = true;
            done = false;
        }
        self.draw();
        if done {
            self.halt();
            self.at = self.duration();
            self.ended = true;
            self.link.tell(id, MediaUpdate::Time(self.at));
            self.link.tell(id, MediaUpdate::Ended);
        } else if self.told.elapsed() >= TELL {
            self.told = Instant::now();
            self.link.tell(id, MediaUpdate::Time(self.position()));
        }
    }

    fn seek(&mut self, id: MediaId, to: f64) {
        self.halt();
        (self.ended, self.tail) = (false, false);
        self.at = to.max(0.0);
        if self.has_content() {
            self.at = self.at.min(self.duration());
            self.draw();
            self.link.tell(id, MediaUpdate::Seeked(self.at));
        }
    }

    /// The file has arrived.
    fn loaded(&mut self, id: MediaId, bytes: Result<(Vec<u8>, Held), String>) {
        let failed = |why, message: &str| MediaUpdate::Failed(why, message.to_owned());
        let Ok((bytes, held)) = bytes else {
            return self.link.tell(
                id,
                failed(MediaFailure::Network, "the media could not be fetched"),
            );
        };
        let bytes = Arc::new(bytes);
        let film = match self.shows {
            true => Film::open(&bytes),
            false => Ok(None),
        };
        let clip = Decoder::open(bytes);
        let (film, clip) = match film {
            Ok(film) if film.is_some() || clip.is_some() => (film, clip),
            _ => {
                return self.link.tell(
                    id,
                    failed(MediaFailure::NotSupported, "the media cannot be decoded"),
                )
            }
        };
        let size = film.as_ref().map_or((0, 0), Film::size);
        (self.clip, self.film, self._held) = (clip, film, Some(held));
        let duration = self.duration();
        self.at = self.at.min(duration);
        self.link.tell(id, MediaUpdate::Metadata { duration, size });
        self.link
            .tell(id, MediaUpdate::Buffered(vec![(0.0, duration)]));
        self.link
            .tell(id, MediaUpdate::Ready(MediaReadiness::EnoughData));
        self.link.tell(id, MediaUpdate::Idle);
        self.draw();
    }
}

fn play(commands: &Receiver<Command>) {
    let mut players: HashMap<MediaId, Player> = HashMap::new();
    loop {
        let first = if players.values().any(|p| p.runs() || p.catches_up()) {
            let films = players
                .values()
                .any(|p| p.runs() && p.film.is_some() || p.catches_up());
            match commands.recv_timeout(if films { FILM_TICK } else { TICK }) {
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
            obey(&mut players, command);
        }
        for (&id, player) in &mut players {
            player.step(id);
        }
    }
}

fn obey(players: &mut HashMap<MediaId, Player>, command: Command) {
    let id = match &command {
        Command::Open(id, link, shows) => {
            players.insert(*id, Player::new(link.clone(), *shows));
            return;
        }
        Command::Close(id) => {
            players.remove(id);
            return;
        }
        Command::Loaded(id, _)
        | Command::Play(id)
        | Command::Pause(id)
        | Command::Seek(id, _)
        | Command::Rate(id, ..)
        | Command::Volume(id, _)
        | Command::Suspend(id, _) => *id,
    };
    let Some(player) = players.get_mut(&id) else {
        return;
    };
    match command {
        Command::Loaded(_, bytes) => player.loaded(id, bytes),
        Command::Play(_) => {
            if player.ended {
                (player.ended, player.tail, player.at) = (false, false, 0.0);
            }
            player.want = true;
        }
        Command::Pause(_) => {
            player.halt();
            player.want = false;
        }
        Command::Seek(_, to) => player.seek(id, to),
        Command::Rate(_, rate, keeps_pitch) => {
            player.halt();
            (player.rate, player.keeps_pitch) = (rate, keeps_pitch);
        }
        Command::Volume(_, volume) => {
            // Between silence and sound the output comes or goes.
            if (volume > 0.0) != (player.volume > 0.0) {
                player.halt();
            } else if let Some(speaker) = &mut player.speaker {
                speaker.set_volume(volume);
            }
            player.volume = volume;
        }
        Command::Suspend(_, on) => {
            if on {
                player.halt();
            }
            player.suspended = on;
        }
        Command::Open(..) | Command::Close(_) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn types() {
        let mac = cfg!(target_os = "macos");
        let says = |t| can_play_type(t) != MediaSupport::No;
        assert_eq!(says("audio/mpeg"), mac);
        assert_eq!(says("audio/mp4; codecs=\"mp4a.40.2\""), mac);
        assert!(!says("audio/ogg"));
        assert_eq!(says("video/mp4; codecs=\"avc1.42E01E, mp4a.40.2\""), mac);
        assert!(!says("video/mp4; codecs=\"hvc1\""));
        assert!(!says("audio/mp4; codecs=\"avc1.42E01E\""));
        assert!(!says("video/webm"));
        assert!(!says("audio/mp4; codecs=\"opus\""));
        assert_eq!(content_range("bytes 0-9/10"), Some((0, 9, Some(10))));
        assert_eq!(content_range("bytes 0-9"), None);
    }
}
