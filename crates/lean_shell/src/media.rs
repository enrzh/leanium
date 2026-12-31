//! The players of `<audio>`, `<video>` and `new Audio()`: `lean_js` says what
//! is wanted, this fetches the file through the gate of every sub-resource and
//! one thread for the whole process plays it with `lean_sys`; `lean_decode` has it
//! decoded in fenced processes.
//! Neither the thread nor the decoders of the system exist before the first
//! player. No player of the system ever gets a URL.
//!
//! Each player has a thread of its own, which may wait for bytes. A file is
//! asked for in ranges of [`PIECE`] bytes, each with its own time limit, and
//! only a window of it is kept, see [`stream`](crate::stream); one from a
//! server without ranges is played while it arrives and held as a whole. The
//! frames of a film ([`film`](crate::film)) wait in one place per player, where a newer one
//! takes that of an older one.
//!
//! What script feeds piece by piece, through a `MediaSource`, is played by
//! [`mse_play`](crate::mse_play) instead, and so is a file of
//! [`webm`](crate::webm).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use lean_dom::NodeId;
use lean_decode::audio::Decoder;
use lean_decode::Denied;
use lean_ipc::stage::Film as Picture;
use lean_js::{
    MediaFailure, MediaId, MediaPreload, MediaReadiness, MediaRequest, MediaSupport, MediaUpdate,
};
use lean_net::{CancelHandle, Client};
use lean_style::Url;

use crate::codecs;
use crate::controls::State;
use crate::far::speaker::Speaker;
use crate::film::{Film, Frame};
use crate::held::Held;
use crate::hls;
use crate::live_play::Live;
use crate::mse::Stock;
use crate::mse_play::Left;
use crate::playlists::{Place, MARK, MAX_LIST};
use crate::script_host::Bell;
use crate::small::{shrink, Small};
use crate::security::{
    stream_subresource, Carriage, Credentials, Destination, PageSecurity, Part, RequestMode,
    SubresourceRequest, Tainting,
};
use crate::segments::AUDIO;
use crate::web_audio::Tap;
use crate::stream::{Reader, Stream, HELD, MAX_WHOLE, SOUND as CLIP};
use crate::webm::{begins, is_ours, Feed, Feeder};

/// Players that a document has at once.
const MAX_PLAYERS: usize = 32;
/// What is shorter, in seconds, is nothing that the keys of the keyboard are for.
const NOISE: f64 = 5.0;
/// What one request asks for.
const PIECE: usize = 2 << 20;
/// How long a piece of a file may take.
const TIMEOUT: Duration = Duration::from_secs(120);
/// And a piece of a stream, which is needed soon.
const PATIENT: Duration = Duration::from_secs(30);
/// A captured page is not finished while a file is on its way or a sound has
/// just begun, but no longer than this.
const PATIENCE: Duration = Duration::from_millis(1500);
/// How often the player thread looks after what plays, and tells the time.
pub(crate) const TICK: Duration = Duration::from_millis(30);
pub(crate) const FILM_TICK: Duration = Duration::from_millis(12);
const TELL: Duration = Duration::from_millis(250);

pub(crate) static SOUND: AtomicBool = AtomicBool::new(false);

/// Lets pages be heard from now on. Without it a clock stands in for the output
/// of the system, as is right for the headless binary and for tests.
pub fn use_sound() {
    SOUND.store(true, Ordering::Relaxed);
}

/// What `canPlayType` says: the same on every machine, but for some codecs of
/// films, see [`codecs`](crate::codecs).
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
    if matches!(essence.as_str(), "audio/ogg" | "application/ogg") && codecs.as_deref() == Some("flac") {
        return MediaSupport::Probably;
    }
    if let Some(answer) = codecs::webm(&essence, codecs.as_deref()) {
        return answer;
    }
    // A list of what is in MP4, or in TS with the same codecs.
    let stream = matches!(
        essence.as_str(),
        "application/vnd.apple.mpegurl" | "application/x-mpegurl" | "audio/mpegurl" | "audio/x-mpegurl"
    );
    let essence = if stream { "video/mp4".to_owned() } else { essence };
    let film = matches!(essence.as_str(), "video/mp4" | "video/x-m4v");
    let mp4 = film || matches!(essence.as_str(), "audio/mp4" | "audio/x-m4a" | "audio/m4a");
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
        None if matches!(essence.as_str(), "audio/mpeg" | "audio/aac" | "audio/flac" | "audio/x-flac") => {
            MediaSupport::Probably
        }
        None => MediaSupport::Maybe,
        Some(list)
            if list.split(',').all(|c| {
                let c = c.trim();
                let other = codecs::kind_of(c, false).filter(|_| mp4);
                allowed.contains(&c) || other.is_some_and(|kind| film || kind == AUDIO)
            }) =>
        {
            MediaSupport::Probably
        }
        Some(_) => MediaSupport::No,
    }
}

/// What script wants done, in order.
pub(crate) enum MediaOrder {
    /// And whether it is a `<video>`, and what script feeds it with, if it does.
    Open(MediaRequest, bool, Option<Arc<Stock>>),
    /// The same for the tracks of a stream.
    Live(MediaRequest, bool, Arc<Live>),
    /// Script has changed what it feeds it with.
    Fed(MediaId),
    Play(MediaId),
    Pause(MediaId),
    Seek(MediaId, f64),
    Rate(MediaId, f64, bool),
    Volume(MediaId, f64),
    Close(MediaId),
    /// Its sound goes to an `AudioContext` from now on.
    Tap(MediaId, Arc<Tap>),
}

type News = (MediaId, MediaUpdate);

/// Where the thread tells what has happened.
#[derive(Clone)]
pub(crate) struct Link {
    news: Sender<News>,
    bell: Bell,
    /// The newest frame that the page has not taken.
    frame: Arc<Mutex<Option<Frame>>>,
}

impl Link {
    pub fn show(&self, frame: Frame) {
        let mut slot = self.frame.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.replace(frame).is_none() {
            self.bell.ring();
        }
    }

    pub fn tell(&self, id: MediaId, update: MediaUpdate) {
        if self.news.send((id, update)).is_ok() {
            self.bell.ring();
        }
    }
}

pub(crate) enum Command {
    /// And what asks for more, if it is not all here.
    Load(Arc<Stream>, Option<Arc<Web>>),
    /// There are other samples than before, see [`mse_play`](crate::mse_play).
    Fed,
    Play,
    Pause,
    Seek(f64),
    Rate(f64, bool),
    Volume(f64),
    Suspend(bool),
    Tap(Arc<Tap>),
}

// ----- the side of a document -----

/// Where the content of a player comes from, until it is asked for.
enum Source {
    /// With its room, so that one that is never loaded counts too.
    Bytes(Vec<u8>, Held),
    Web(Box<SubresourceRequest>),
    Refused,
}

struct Own {
    /// To the thread of the player, which ends when this is dropped.
    thread: Sender<Command>,
    stream: Arc<Stream>,
    source: Option<(Source, Arc<Client>, Arc<PageSecurity>)>,
    cancel: CancelHandle,
    /// Since when the file is on its way.
    loading: Option<Instant>,
    /// Since when script has wanted it to play.
    playing: Option<Instant>,
    audible: bool,
    ended: bool,
    /// Where it is and how long, as told last.
    at: f64,
    duration: f64,
    volume: f64,
    element: NodeId,
    frame: Arc<Mutex<Option<Frame>>>,
    shown: u32,
    /// Set if a part of the file is of another origin without CORS.
    opaque: Arc<AtomicBool>,
    tap: Option<Arc<Tap>>,
    live: Option<Arc<Live>>,
}

impl Own {
    fn send(&self, command: Command) {
        let _ = self.thread.send(command);
    }
}

impl Drop for Own {
    fn drop(&mut self) {
        self.cancel.cancel();
        // Its thread may be waiting for bytes.
        self.stream.close();
        if let Some(tap) = &self.tap {
            tap.end();
        }
        if let Some(live) = &self.live {
            live.end();
        }
    }
}

/// The players of a document. Dropping it ends them all.
#[derive(Default)]
pub(crate) struct PageMedia {
    players: HashMap<MediaId, Own>,
    /// Made with the first player.
    link: Option<(Sender<News>, Receiver<News>)>,
    /// The film that the browser shows in a small window.
    small: Option<Small>,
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
            MediaOrder::Open(request, film, stock) => {
                self.open(request, film, stock, None, client, page, bell);
            }
            MediaOrder::Live(request, film, live) => self.open(request, film, None, Some(live), client, page, bell),
            MediaOrder::Fed(id) => {
                if let Some(own) = self.players.get(&id) {
                    own.send(Command::Fed);
                }
            }
            MediaOrder::Play(id) => {
                let Some(own) = self.players.get_mut(&id) else {
                    return;
                };
                own.playing = Some(Instant::now());
                own.stream.set_eager();
                load(own);
                own.send(Command::Play);
            }
            MediaOrder::Pause(id) => {
                let Some(own) = self.players.get_mut(&id) else {
                    return;
                };
                own.playing = None;
                own.send(Command::Pause);
            }
            MediaOrder::Seek(id, to) => {
                let Some(own) = self.players.get_mut(&id) else {
                    return;
                };
                (own.ended, own.at) = (false, to.max(0.0));
                own.send(Command::Seek(to));
            }
            MediaOrder::Rate(id, rate, pitch) => {
                if let Some(own) = self.players.get(&id) {
                    own.send(Command::Rate(rate, pitch));
                }
            }
            MediaOrder::Volume(id, volume) => {
                let Some(own) = self.players.get_mut(&id) else {
                    return;
                };
                (own.audible, own.volume) = (volume > 0.0, volume);
                own.send(Command::Volume(volume));
            }
            MediaOrder::Close(id) => drop(self.players.remove(&id)),
            MediaOrder::Tap(id, tap) => match self.players.get_mut(&id) {
                Some(own) => {
                    tap.judge(&own.opaque);
                    own.send(Command::Tap(tap.clone()));
                    own.tap = Some(tap);
                }
                None => tap.end(),
            },
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn open(
        &mut self,
        request: MediaRequest,
        film: bool,
        stock: Option<Arc<Stock>>,
        live: Option<Arc<Live>>,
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
        if stock.is_some() && url.as_ref().is_some_and(|u| !page.allows_media(u)) {
            let why = "the source is not allowed".to_owned();
            return link.tell(id, MediaUpdate::Failed(MediaFailure::NotSupported, why));
        }
        let fed = stock.is_some() || live.is_some();
        let source = match (request.blob, url) {
            // Nothing is loaded.
            _ if fed => Source::Refused,
            (Some(blob), url) => {
                // One that is forbidden is as if it were broken.
                let mut held = HELD.share();
                if url.is_none_or(|u| page.allows_media(&u))
                    && blob.bytes.len() <= MAX_WHOLE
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
                wanted.detail = Some(if film { "video" } else { "audio" });
                wanted.accept = match film {
                    true => "video/*;q=0.9,audio/*;q=0.6,*/*;q=0.5",
                    false => "audio/*;q=0.9,*/*;q=0.5",
                };
                Source::Web(Box::new(wanted))
            }
            (None, None) => Source::Refused,
        };
        let (thread, commands) = channel();
        let (frame, stream) = (link.frame.clone(), Stream::new());
        let failed = link.clone();
        if let Some(live) = &live {
            live.attach(thread.clone());
        }
        let own_live = live.clone();
        let spawned = std::thread::Builder::new()
            .name("media".into())
            // Its decoders are those of the page.
            .spawn(lean_sys::same_job(move || match (stock, live) {
                (Some(stock), _) => crate::mse_play::play(&commands, link, stock, film, id),
                (_, Some(live)) => crate::live_play::play(&commands, &link, &live, film, id),
                _ => play(&commands, Player::new(link, film), id),
            }));
        if spawned.is_err() {
            return failed.tell(
                id,
                MediaUpdate::Failed(MediaFailure::NotSupported, "no thread".to_owned()),
            );
        }
        let mut own = Own {
            thread,
            stream,
            source: (!fed).then(|| (source, client.clone(), page.clone())),
            cancel: CancelHandle::default(),
            loading: None,
            playing: None,
            audible: true,
            ended: false,
            at: 0.0,
            duration: 0.0,
            volume: 1.0,
            element: request.element,
            frame,
            shown: 0,
            opaque: Arc::default(),
            tap: None,
            live: own_live,
        };
        if request.preload == MediaPreload::Auto {
            own.stream.set_eager();
        }
        if request.preload != MediaPreload::None {
            load(&mut own);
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
                MediaUpdate::Metadata { duration, .. } => {
                    (own.loading, own.duration) = (None, *duration);
                }
                MediaUpdate::Duration(duration) => own.duration = *duration,
                MediaUpdate::Time(at) | MediaUpdate::Seeked(at) => own.at = *at,
                MediaUpdate::Ended => own.ended = true,
                MediaUpdate::Failed(..) => (own.loading, own.playing) = (None, None),
                _ => {}
            }
        }
        news
    }

    /// What each player is doing, by its element.
    pub fn states(&self) -> impl Iterator<Item = (NodeId, State)> + '_ {
        self.players.values().map(|own| {
            let state = State {
                playing: own.playing.is_some() && !own.ended,
                at: own.at,
                duration: own.duration,
                volume: own.volume,
            };
            (own.element, state)
        })
    }

    /// The frames that have come since the last call.
    pub fn frames(&mut self) -> Vec<(NodeId, MediaId, Frame, bool)> {
        let PageMedia { players, small, .. } = self;
        let take = |(&id, own): (&MediaId, &mut Own)| {
            let frame = own
                .frame
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()?;
            own.shown = own.shown.saturating_add(1);
            if let Some(small) = small.as_mut().filter(|s| s.film == own.element && s.free) {
                small.next = shrink(frame.width, frame.height, &frame.pixels);
                small.free = small.next.is_none();
            }
            Some((own.element, id, frame, !own.opaque.load(Ordering::Acquire)))
        };
        players.iter_mut().filter_map(take).collect()
    }

    /// From now on the pictures of this film are for the small window, too.
    pub fn show_small(&mut self, film: Option<NodeId>) {
        self.small = film.map(|film| Small { film, next: None, free: true });
    }

    /// Whether the element has a player.
    pub fn has(&self, film: NodeId) -> bool {
        self.players.values().any(|own| own.element == film)
    }

    /// The next one for it.
    pub fn take_small(&mut self) -> Option<Picture> {
        self.small.as_mut()?.next.take()
    }

    /// It has shown the last one.
    pub fn small_is_free(&mut self) {
        if let Some(small) = &mut self.small {
            small.free = true;
        }
    }

    /// What the user would name if he was asked what plays: the film in the small window, or what
    /// is heard and no short noise, or else what was named `last` and is still there.
    pub fn on_stage(&self, last: Option<NodeId>) -> Option<(NodeId, State)> {
        let of = |node: NodeId| self.states().find(|s| s.0 == node);
        let small = self.small.as_ref().and_then(|s| of(s.film));
        let heard = || {
            let long = |s: &State| !s.duration.is_finite() || s.duration >= NOISE;
            self.states().find(|(_, s)| s.playing && s.volume > 0.0 && long(s))
        };
        let old = || last.and_then(of).filter(|s| s.1.playing);
        let audible = || old().filter(|s| s.1.volume > 0.0);
        let video = || self.players.values().find(|p| p.shown > 0 && p.playing.is_some() && !p.ended).and_then(|p| of(p.element));
        small.or_else(audible).or_else(heard).or_else(old).or_else(video).or_else(|| last.and_then(of))
    }

    /// Whether this player has delivered a video frame.
    pub fn has_picture(&self, node: NodeId) -> bool {
        self.players.values().any(|p| p.element == node && p.shown > 0)
    }

    /// How many frames of a player have been shown.
    pub fn shown(&self, id: MediaId) -> u32 {
        self.players.get(&id).map_or(0, |own| own.shown)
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
        for own in self.players.values() {
            own.send(Command::Suspend(on));
        }
    }
}

/// Sends for the file of a player, once.
fn load(own: &mut Own) {
    let Some((source, client, page)) = own.source.take() else {
        return;
    };
    own.loading = Some(Instant::now());
    let stream = own.stream.clone();
    let mut more = None;
    match source {
        Source::Bytes(bytes, held) => {
            // The stream takes room of its own for its copy.
            drop(held);
            if stream.start(Some(bytes.len()), false) && stream.append(0, &bytes) {
                stream.finish();
            } else {
                stream.fail("there is too much media".into());
            }
        }
        Source::Refused => stream.fail("the source is not allowed".into()),
        Source::Web(request) => {
            let web = Arc::new(Web {
                client,
                page,
                request: *request,
                cancel: own.cancel.clone(),
                opaque: own.opaque.clone(),
                url: OnceLock::new(),
            });
            more = Some(web.clone());
            let into = stream.clone();
            let spawned = std::thread::Builder::new()
                .name("media fetch".into())
                .spawn(lean_sys::same_job(move || {
                    if let Err(why) = fetch(&web, &into) {
                        into.fail(why);
                    }
                }));
            if spawned.is_err() {
                stream.fail("no thread".into());
            }
        }
    }
    own.send(Command::Load(stream, more));
}

/// The way of a player to its server.
pub(crate) struct Web {
    client: Arc<Client>,
    page: Arc<PageSecurity>,
    request: SubresourceRequest,
    cancel: CancelHandle,
    opaque: Arc<AtomicBool>,
    /// Where the file is, after all redirections.
    url: OnceLock<String>,
}

/// Every list, key and piece of a stream is asked for like the first file.
impl hls::Get for Arc<Web> {
    fn get(&self, place: &Place, most: usize) -> Result<hls::Answer, String> {
        let mut request = self.request.clone();
        request.url = Url::parse(&place.url).map_err(|_| "no address")?;
        if let Some((from, to)) = place.range {
            if to.saturating_sub(from) >= most as u64 {
                return Err("the piece is too large".into());
            }
            request.headers.push(("Range".into(), format!("bytes={from}-{to}")));
        }
        let how = Carriage {
            cancel: self.cancel.clone(),
            ..Carriage::default()
        };
        let (mut bytes, mut held, mut full) = (Vec::new(), HELD.share(), false);
        let mut opaque = false;
        let (mut url, mut whole, mut wrong) = (String::new(), false, None);
        let mut take = |data: &[u8]| {
            let all = bytes.len().saturating_add(data.len());
            let fits = all <= most && held.grow_to(all) && bytes.try_reserve(data.len()).is_ok();
            if fits {
                bytes.extend_from_slice(data);
            }
            full |= !fits;
            fits
        };
        let done = stream_subresource(
            &self.client,
            &self.page,
            &request,
            (PATIENT, most),
            &how,
            &mut |part| match part {
                Part::Head(answer) => {
                    opaque = answer.tainting == Tainting::Opaque;
                    if opaque {
                        self.opaque.store(true, Ordering::Release);
                    }
                    let response = answer.into_internal();
                    let told = response.header("content-range").and_then(content_range);
                    let good = match (response.status, place.range) {
                        (206, Some(range)) => told.is_some_and(|t| (t.0, t.1) == range),
                        (200..=299, _) => response.status != 206,
                        _ => false,
                    };
                    whole = response.status != 206;
                    url.clone_from(&response.final_url);
                    if !good {
                        wrong = Some(format!("HTTP status {}", response.status));
                    }
                    good && take(&response.body)
                }
                Part::Data(data) => take(data),
            },
        );
        if let Some(why) = wrong {
            return Err(why);
        }
        done?;
        if full {
            return Err("the piece is too large".into());
        }
        // A server without ranges has sent all.
        if let Some((from, to)) = place.range.filter(|_| whole) {
            let to = usize::try_from(to).ok().and_then(|to| to.checked_add(1));
            let part = usize::try_from(from).ok().zip(to).and_then(|(from, to)| bytes.get(from..to));
            bytes = part.ok_or("the piece is not there")?.to_vec();
        }
        Ok(hls::Answer { bytes, url, held, opaque })
    }
}

/// The feeder of a stream whose first list is this file.
fn list_feeder(stream: Arc<Stream>, web: Arc<Web>, shows: bool) -> (Box<dyn Feed>, Arc<Stock>) {
    let from = web.clone();
    let first = Box::new(move || {
        let (mut text, mut piece) = (Vec::new(), vec![0; 64 << 10]);
        loop {
            let n = stream.read(CLIP, text.len(), &mut piece);
            text.extend_from_slice(piece.get(..n)?);
            if n < piece.len() {
                break;
            }
            if text.len() > MAX_LIST {
                return None;
            }
        }
        stream.release(CLIP);
        let text = hls::list_text(text, from.opaque.load(Ordering::Acquire)).filter(|_| !stream.failed())?;
        Some((text, from.url.get()?.clone()))
    });
    let (feeder, stock) = hls::Feeder::new(first, Box::new(web), shows);
    (Box::new(feeder), stock)
}

/// Fills the stream: the first request tells whether the server has ranges,
/// further ones follow what the player wants until it is gone.
fn fetch(web: &Web, stream: &Stream) -> Result<(), String> {
    let mut first: Option<Head> = None;
    let (mut from, mut to) = (0, PIECE - 1);
    loop {
        let mut request = web.request.clone();
        request
            .headers
            .push(("Range".into(), format!("bytes={from}-{to}")));
        let how = Carriage {
            cancel: web.cancel.clone(),
            ..Carriage::default()
        };
        let (mut at, mut stopped, mut wrong) = (from, false, None);
        let take = |at: &mut usize, bytes: &[u8]| {
            let goes_on = stream.append(*at, bytes);
            *at = at.saturating_add(bytes.len());
            goes_on
        };
        let done = stream_subresource(
            &web.client,
            &web.page,
            &request,
            (TIMEOUT, MAX_WHOLE),
            &how,
            &mut |part| match part {
                Part::Head(answer) => {
                    // The page never reads these bytes, so opaque ones can be
                    // played; a canvas that they are drawn on is not for
                    // script then.
                    let hidden = answer.tainting == Tainting::Opaque;
                    if hidden {
                        web.opaque.store(true, Ordering::Release);
                    }
                    let response = answer.into_internal();
                    let head = Head::of(&response, hidden);
                    match accept(stream, first.as_ref(), &head, from) {
                        Ok(()) => {
                            web.url.get_or_init(|| head.url.clone());
                            first.get_or_insert(head);
                        }
                        Err(why) => {
                            wrong = Some(why);
                            return false;
                        }
                    }
                    stopped = !take(&mut at, &response.body);
                    !stopped
                }
                Part::Data(data) => {
                    stopped = !take(&mut at, data);
                    !stopped
                }
            },
        );
        if let Some(why) = wrong {
            return Err(why);
        }
        if !stopped {
            done?;
            if first.as_ref().is_none_or(|f| f.status != 206) {
                stream.finish();
                return Ok(());
            }
            if at == from {
                return Err("the server sends nothing".into());
            }
        }
        // Without ranges there is nothing to go on with.
        if first.as_ref().is_none_or(|f| f.status != 206) {
            return Ok(());
        }
        match stream.next(PIECE) {
            Some(range) => (from, to) = range,
            None => return Ok(()),
        }
    }
}

/// Looks at the head of an answer. Every piece is of the same file from the
/// same place.
fn accept(stream: &Stream, first: Option<&Head>, head: &Head, from: usize) -> Result<(), String> {
    let changed = || "the file has changed on its way".to_owned();
    match (first, head.status) {
        (None, 206) => {
            let Some((0, _, Some(total))) = head.range else {
                return Err("the server sent another range".into());
            };
            let total = usize::try_from(total).unwrap_or(usize::MAX);
            stream
                .start(Some(total), true)
                .then_some(())
                .ok_or_else(|| "the file is too large".into())
        }
        (None, 200..=299) => stream
            .start(head.length, false)
            .then_some(())
            .ok_or_else(|| "the file is too large".into()),
        (Some(first), 206) => {
            // A service worker can make one part of what another site has.
            let same = head.opaque == first.opaque
                && head.url == first.url
                && head.validator == first.validator
                && head.range.map(|r| (r.0, r.2)) == first.range.map(|r| (from as u64, r.2));
            same.then_some(()).ok_or_else(changed)
        }
        (None, status) => Err(format!("HTTP status {status}")),
        (Some(_), _) => Err(changed()),
    }
}

/// What the head of an answer says.
struct Head {
    status: u16,
    /// The page may not read it.
    opaque: bool,
    url: String,
    /// `ETag`, or else `Last-Modified`.
    validator: Option<String>,
    range: Option<(u64, u64, Option<u64>)>,
    /// Of a body that is not compressed.
    length: Option<usize>,
}

impl Head {
    fn of(response: &lean_net::Response, opaque: bool) -> Head {
        let plain = response
            .header("content-encoding")
            .is_none_or(|v| v.trim().eq_ignore_ascii_case("identity"));
        Head {
            status: response.status,
            opaque,
            url: response.final_url.clone(),
            validator: response
                .header("etag")
                .or_else(|| response.header("last-modified"))
                .map(str::to_owned),
            range: response.header("content-range").and_then(content_range),
            length: response
                .header("content-length")
                .filter(|_| plain)
                .and_then(|v| v.trim().parse().ok()),
        }
    }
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
    stream: Option<Arc<Stream>>,
    /// A file that another kind of player goes on with.
    webm: Option<(Box<dyn Feed>, Arc<Stock>)>,
    clip: Option<Decoder>,
    film: Option<Film>,
    /// Of a `<video>`.
    shows: bool,
    /// The sound has ended before the film.
    tail: bool,
    /// Only while it plays with sound.
    speaker: Option<Speaker>,
    tap: Option<Arc<Tap>>,
    /// Waits for more of the file.
    buffering: bool,
    /// Nothing is fetched for now.
    idle: bool,
    broken: bool,
    /// What was last said about the parts that are here.
    buffered: Vec<(f64, f64)>,
    looked: Instant,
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
            stream: None,
            webm: None,
            clip: None,
            film: None,
            shows,
            tail: false,
            speaker: None,
            tap: None,
            buffering: false,
            idle: false,
            broken: false,
            buffered: Vec::new(),
            looked: Instant::now(),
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

    fn runs(&self) -> bool {
        self.want
            && !self.suspended
            && !self.ended
            && !self.buffering
            && !self.broken
            && self.rate > 0.0
            && self.has_content()
    }

    /// After an error. Its processes end now, not with the element.
    fn give_up(&mut self) {
        self.halt();
        (self.broken, self.buffering) = (true, false);
        (self.clip, self.film) = (None, None);
    }

    /// Whether the process of the sound or of the film is lost, which is the end:
    /// the element has an `error` then.
    fn lost(&mut self, id: MediaId) -> bool {
        let lost = self.clip.as_ref().is_some_and(Decoder::is_lost) || self.film.as_ref().is_some_and(Film::is_lost);
        if lost && !self.broken {
            self.give_up();
            let why = "the media cannot be decoded".to_owned();
            self.link.tell(id, MediaUpdate::Failed(MediaFailure::Decode, why));
        }
        lost
    }

    /// Stops for bytes that are not here yet, goes on when they are, and tells
    /// what of the file is here.
    fn mind(&mut self, id: MediaId) {
        let Some(stream) = self.stream.clone() else {
            return;
        };
        if self.broken || self.lost(id) {
            return;
        }
        if stream.failed() {
            self.give_up();
            let why = "the media could not be fetched".to_owned();
            return self
                .link
                .tell(id, MediaUpdate::Failed(MediaFailure::Network, why));
        }
        let (parts, len) = stream.held();
        let duration = self.duration();
        let film = self.film.as_ref().map_or(0.0, Film::rate);
        let second = (len as f64 / duration.max(0.1)).max(film);
        let ahead = stream.ahead();
        // Half a second to go on, three to begin again.
        if !self.buffering && ahead < (second * 0.5).clamp(65536.0, 2e6) as usize {
            self.halt();
            self.buffering = true;
            self.link
                .tell(id, MediaUpdate::Ready(MediaReadiness::CurrentData));
        } else if self.buffering && ahead >= (second * 3.0).clamp(262_144.0, 8e6) as usize {
            self.buffering = false;
            self.link
                .tell(id, MediaUpdate::Ready(MediaReadiness::EnoughData));
        }
        if self.idle != (ahead == usize::MAX) {
            self.idle = !self.idle;
            let now = if self.idle {
                MediaUpdate::Idle
            } else {
                MediaUpdate::Loading
            };
            self.link.tell(id, now);
        }
        if len > 0 && (self.looked.elapsed() >= TELL || self.buffered.is_empty()) {
            self.looked = Instant::now();
            let time = |byte: usize| duration * byte as f64 / len as f64;
            let ranges: Vec<(f64, f64)> = parts
                .iter()
                .take(16)
                .map(|&(from, to)| (time(from), time(to)))
                .collect();
            if ranges != self.buffered {
                self.buffered.clone_from(&ranges);
                self.link.tell(id, MediaUpdate::Buffered(ranges));
            }
        }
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

    /// Ends the processes of a page that is frozen. They come back at the same
    /// place when it plays or shows something again.
    fn rest(&mut self) {
        if let Some(film) = &mut self.film {
            film.rest();
        }
        if let Some(clip) = &self.clip {
            clip.rest();
        }
    }

    fn begin(&mut self) {
        let sound = self.volume > 0.0 && !self.tail && (self.tap.is_some() || SOUND.load(Ordering::Relaxed));
        if let Some(clip) = self.clip.as_mut().filter(|_| sound) {
            // Without a device the clock stands in.
            self.speaker = Speaker::of_player(self.tap.as_ref(), clip.rate(), clip.channels()).and_then(|mut speaker| {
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
            return;
        }
        if self.since.is_none() {
            self.begin();
        } else if let (Some(speaker), Some(clip)) = (&mut self.speaker, &mut self.clip) {
            speaker.fill(clip);
        }
        // Else it would only have ended.
        if self.lost(id) {
            return;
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
        if self.lost(id) {
            return;
        }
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
            if let Some(film) = &mut self.film {
                film.again();
            }
            self.draw();
        }
        if self.has_content() || self.broken {
            self.link.tell(id, MediaUpdate::Seeked(self.at));
        }
    }

    /// The file is on its way. Waits for what tells its length and kind.
    fn loaded(&mut self, id: MediaId, stream: Arc<Stream>) {
        let failed = |why, message: &str| MediaUpdate::Failed(why, message.to_owned());
        let network = failed(MediaFailure::Network, "the media could not be fetched");
        if stream.len().is_none() {
            return self.link.tell(id, network);
        }
        let film = match self.shows {
            true => Film::open(&stream),
            false => Ok(None),
        };
        let silent = matches!(&film, Ok(Some(film)) if !film.has_sound());
        let clip = match silent {
            true => Ok(None),
            false => Decoder::open(Arc::new(Reader(stream.clone(), CLIP))).map(Some),
        };
        if !matches!(clip, Ok(Some(_))) {
            stream.release(CLIP);
        }
        let (film, clip) = match content(film, clip) {
            Ok(content) => content,
            Err(_) if stream.failed() => return self.link.tell(id, network),
            Err(why) => return self.link.tell(id, failed(MediaFailure::NotSupported, why)),
        };
        let size = film.as_ref().map_or((0, 0), Film::size);
        (self.clip, self.film, self.stream) = (clip, film, Some(stream));
        let duration = self.duration();
        self.at = self.at.min(duration);
        self.link.tell(id, MediaUpdate::Metadata { duration, size });
        self.link
            .tell(id, MediaUpdate::Ready(MediaReadiness::CurrentData));
        self.buffering = true;
        self.draw();
        self.mind(id);
    }
}

/// What is played of a file, given what came of its film and of its sound. An
/// error is why nothing is. A film is only silent if it has no sound, or one of a
/// kind that is not decoded; if the decoder was lost or there was none to be had,
/// that says nothing about the file.
fn content<F, C>(film: Result<Option<F>, ()>, clip: Result<Option<C>, Denied>) -> Result<(Option<F>, Option<C>), &'static str> {
    match (film, clip) {
        (Ok(film), Ok(clip)) if film.is_some() || clip.is_some() => Ok((film, clip)),
        (Ok(Some(film)), Err(Denied::Unfit)) => Ok((Some(film), None)),
        (_, Err(Denied::Busy)) => Err("the page plays too much at once"),
        _ => Err("the media cannot be decoded"),
    }
}

fn play(commands: &Receiver<Command>, mut player: Player, id: MediaId) {
    loop {
        let first = if player.runs() || player.buffering && !player.suspended {
            let tick = if player.film.is_some() {
                FILM_TICK
            } else {
                TICK
            };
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
            obey(&mut player, id, command);
        }
        if let Some(source) = player.webm.take() {
            let left = Left {
                want: player.want,
                suspended: player.suspended,
                volume: player.volume,
                rate: player.rate,
                keeps_pitch: player.keeps_pitch,
                at: player.at,
                tap: player.tap,
            };
            return crate::mse_play::play_file(commands, player.link, source, player.shows, id, &left);
        }
        player.mind(id);
        player.step(id);
    }
}

fn obey(player: &mut Player, id: MediaId, command: Command) {
    match command {
        Command::Load(stream, _) if is_ours(&stream) => {
            let (feeder, stock) = Feeder::new(stream, player.shows);
            player.webm = Some((Box::new(feeder), stock));
        }
        Command::Load(stream, Some(web)) if begins(&stream, MARK) => {
            player.webm = Some(list_feeder(stream, web, player.shows));
        }
        Command::Load(stream, _) => player.loaded(id, stream),
        // Of another kind of player.
        Command::Fed => {}
        Command::Play => {
            if player.ended {
                (player.ended, player.tail, player.at) = (false, false, 0.0);
            }
            player.want = true;
        }
        Command::Pause => {
            player.halt();
            player.want = false;
        }
        Command::Seek(to) => player.seek(id, to),
        Command::Rate(rate, keeps_pitch) => {
            player.halt();
            (player.rate, player.keeps_pitch) = (rate, keeps_pitch);
        }
        Command::Volume(volume) => {
            // Between silence and sound the output comes or goes.
            if (volume > 0.0) != (player.volume > 0.0) {
                player.halt();
            } else if let Some(speaker) = &mut player.speaker {
                speaker.set_volume(volume);
            }
            player.volume = volume;
        }
        Command::Suspend(on) => {
            if on {
                player.halt();
                player.rest();
            }
            player.suspended = on;
        }
        Command::Tap(tap) => {
            player.halt();
            player.tap = Some(tap);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_audio_reports_time_without_more_commands() {
        let (news, updates) = std::sync::mpsc::channel();
        let link = Link { news, bell: Bell::default(), frame: Arc::default() };
        let live = Arc::<Live>::default();
        let tracks = crate::tracks::Tracks::default();
        tracks.feed(1, true, &Arc::default(), Box::new(|_| {}));
        live.set(vec![tracks.get(1).unwrap()]);
        let (to, commands) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(lean_sys::same_job(move || {
            crate::live_play::play(&commands, &link, &live, false, MediaId(1));
        }));
        to.send(Command::Tap(Arc::default())).unwrap();
        to.send(Command::Play).unwrap();
        let mut times = Vec::new();
        while times.len() < 2 {
            if let (_, MediaUpdate::Time(t)) = updates.recv_timeout(Duration::from_secs(3)).unwrap() {
                times.push(t);
            }
        }
        drop(to);
        thread.join().unwrap();
        assert!(times[1] > times[0]);
    }

    #[test]
    fn a_film_is_only_silent_without_a_sound() {
        let film = || Ok(Some('f'));
        let none: Result<Option<char>, ()> = Ok(None);
        let sound = || Ok(Some('s'));
        assert_eq!(content(film(), sound()), Ok((Some('f'), Some('s'))));
        assert_eq!(content(none, sound()), Ok((None, Some('s'))));
        assert_eq!(content::<_, char>(film(), Ok(None)), Ok((Some('f'), None)));
        assert_eq!(content::<_, char>(film(), Err(Denied::Unfit)), Ok((Some('f'), None)));
        assert!(content::<_, char>(film(), Err(Denied::Lost)).is_err());
        assert!(content::<_, char>(film(), Err(Denied::Busy)).is_err());
        assert!(content::<char, _>(Err(()), sound()).is_err());
        assert!(content::<_, char>(none, Err(Denied::Unfit)).is_err());
    }

    /// The head of a film that a service worker has made does not go together
    /// with the rest of one that the page may not read.
    #[test]
    fn a_file_is_all_hidden_or_not_at_all() {
        let head = |from: u64, opaque: bool| {
            let response = lean_net::Response {
                status: 206,
                headers: vec![("content-range".into(), format!("bytes {from}-{}/100", from + 9))],
                body: Vec::new(),
                final_url: "https://b.test/film".into(),
                mime: String::new(),
                charset: None,
            };
            Head::of(&response, opaque)
        };
        let stream = Stream::new();
        for opaque in [false, true] {
            let first = head(0, opaque);
            assert!(accept(&stream, Some(&first), &head(10, opaque), 10).is_ok());
            assert!(accept(&stream, Some(&first), &head(10, !opaque), 10).is_err());
        }
    }

    #[test]
    fn types() {
        let mac = cfg!(target_os = "macos");
        let says = |t| can_play_type(t) != MediaSupport::No;
        let expected = if mac { MediaSupport::Probably } else { MediaSupport::No };
        for mime in ["audio/mpeg", "audio/aac", "audio/flac", "audio/x-flac", "audio/ogg; codecs=flac", "application/ogg; codecs=flac"] {
            assert_eq!(can_play_type(mime), expected, "{mime}");
        }
        assert_eq!(says("audio/mp4; codecs=\"mp4a.40.2\""), mac);
        assert_eq!(says("audio/ogg"), mac);
        assert_eq!(says("audio/ogg; codecs=opus"), mac);
        assert!(!says("audio/ogg; codecs=vp9") && !says("video/ogg"));
        assert_eq!(says("video/mp4; codecs=\"avc1.42E01E, mp4a.40.2\""), mac);
        assert!(!says("video/mp4; codecs=\"hvc1\""));
        assert!(!says("audio/mp4; codecs=\"avc1.42E01E\""));
        assert_eq!(says("video/webm; codecs=\"vp8\""), mac);
        assert!(!says("audio/mpeg; codecs=\"opus\""));
        for list in ["application/vnd.apple.mpegurl", "application/x-mpegURL", "audio/mpegurl; codecs=\"avc1.4d401e, mp4a.40.2\""] {
            assert_eq!(says(list), mac, "{list}");
        }
        for good in ["audio/webm; codecs=opus", "audio/mp4; codecs=\"opus\"", "video/mp4; codecs=\"avc1.42E01E, opus\""] {
            assert_eq!(says(good), mac, "{good}");
        }
        assert_eq!(content_range("bytes 0-9/10"), Some((0, 9, Some(10))));
        assert_eq!(content_range("bytes 0-9"), None);
    }
}
