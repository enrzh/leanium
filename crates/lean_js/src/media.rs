//! Pictures that script loads, audio and video, and what the page says about
//! what it plays. The rules of the HTML standard for `<audio>` and `<video>`
//! are in `prelude_media.js`; the player is the host's.

use std::collections::HashSet;
use std::sync::atomic::{AtomicU32, Ordering};

use lean_dom::{atoms, Atom, NodeId};

use crate::bindings::{add_native, list_length, node_arg, Args, Ret, Scope, Natives};
use crate::events::{Arg, Call};
use crate::ffi;
use crate::host::{FetchWorker, HostArg};
use crate::runtime::{JsRuntime, JsValue};
use crate::state::Shared;
use crate::strings::{js_str, to_text};
use crate::workers::find_blob;

/// The content behind a `blob:` URL.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BlobData {
    /// Its type, which may be empty.
    pub mime: String,
    /// The bytes.
    pub bytes: Vec<u8>,
    /// Who made the URL, whose origin and policies hold for a document or a
    /// worker made from it.
    pub maker: BlobMaker,
}

/// Who called `URL.createObjectURL`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum BlobMaker {
    /// The document that was asked, or whose script it is.
    #[default]
    Document,
    /// A worker of that document. The host knows the content policy that came
    /// with its script by its number; it still runs, or there is no blob.
    Worker(FetchWorker),
}

/// Script has given an `<img>` a picture, see
/// [`JsHost::load_image`](crate::JsHost::load_image).
#[derive(Clone, Debug)]
pub struct ImageRequest {
    /// The element, which need not be in the document. `srcset`, `sizes` and
    /// `crossorigin` are its attributes.
    pub element: NodeId,
    /// The absolute URL of `src`; empty if it has none or it cannot be parsed.
    pub url: String,
    /// What a `blob:` URL stands for. Script may revoke it at once.
    pub blob: Option<BlobData>,
}

/// How far the picture of an `<img>` is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageState {
    /// It is being fetched.
    Loading = 1,
    /// It is there, or there is none to load.
    Loaded = 2,
    /// It could not be fetched or decoded.
    Broken = 3,
}

/// A player. No two of a process have the same number.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MediaId(pub u32);

/// How sure a host is that it can play a type.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MediaSupport {
    /// It cannot.
    #[default]
    No = 0,
    /// The codecs are not given, or not known.
    Maybe = 1,
    /// It can.
    Probably = 2,
}

/// How much to load before anyone wants to play.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MediaPreload {
    /// Nothing: wait for [`JsHost::media_play`](crate::JsHost::media_play).
    None,
    /// The duration and the size.
    #[default]
    Metadata,
    /// All that is worth it. Also for elements with `autoplay`.
    Auto,
}

/// What a player is to play.
#[derive(Clone, Debug)]
pub struct MediaRequest {
    /// The number of the player.
    pub id: MediaId,
    /// The `<audio>` or `<video>`, which need not be in the document.
    pub element: NodeId,
    /// The absolute URL; empty for a `Blob` that is the `srcObject`.
    pub url: String,
    /// The content, if the page has it: of a `blob:` URL or the `srcObject`.
    pub blob: Option<BlobData>,
    /// The `type` of the `<source>`, or empty.
    pub mime: String,
    /// The `crossorigin` attribute. Without it, the request is not one of CORS.
    pub cross_origin: Option<String>,
    /// How much to load.
    pub preload: MediaPreload,
    /// Nothing is loaded: script feeds it through a `MediaSource`, see
    /// [`JsHost::media_source`](crate::JsHost::media_source).
    pub feeds: bool,
    /// Nothing is loaded either: it plays the tracks that
    /// [`TrackHost::play`](crate::TrackHost::play) names.
    pub live: bool,
}

/// How a `SourceBuffer` takes what is appended.
#[derive(Clone, Debug, PartialEq)]
pub struct BufferSettings {
    /// `timestampOffset`, in seconds.
    pub offset: f64,
    /// Whether its `mode` is `sequence`.
    pub sequence: bool,
    /// `appendWindowStart` and `appendWindowEnd`, the latter perhaps infinite.
    pub window: (f64, f64),
}

/// What script does with a `MediaSource` that is attached to a player. Buffers
/// go by the numbers in [`SourceAnswer::Buffer`], times are in seconds.
#[derive(Clone, Debug, PartialEq)]
pub enum SourceOrder {
    /// A new buffer for media of this type.
    Add(String),
    /// The next bytes for a buffer.
    Append {
        /// Which one.
        buffer: u32,
        /// They need not end where a segment does.
        bytes: Vec<u8>,
        /// Where the element is: what is behind it may go if room is needed.
        at: f64,
    },
    /// What is shown from `from` on and before `to` goes.
    Remove {
        /// Of which buffer.
        buffer: u32,
        /// Where it begins.
        from: f64,
        /// Where it ends, perhaps infinite.
        to: f64,
    },
    /// Forget a segment that has not come completely.
    Reset(u32),
    /// What comes next is of another type.
    Retype(u32, String),
    /// Take it otherwise from now on. Refused in the middle of a segment.
    Set(u32, BufferSettings),
    /// What is in the buffer?
    Buffered(u32),
    /// The buffer is not needed any more.
    Drop(u32),
    /// How long the whole is.
    Duration(f64),
    /// Whether nothing more comes.
    Ended(bool),
}

/// What the host says to a [`SourceOrder`].
#[derive(Clone, Debug, PartialEq)]
pub enum SourceAnswer {
    /// It is done.
    Done,
    /// It cannot be done.
    Refused,
    /// There is no room, and nothing has changed.
    Full,
    /// The number of the new buffer, not 0.
    Buffer(u32),
    /// What is there, in order.
    Ranges(Vec<(f64, f64)>),
    /// The bytes have been read.
    Appended(MediaAppended),
}

/// What came of a [`SourceOrder::Append`].
#[derive(Clone, Debug, PartialEq)]
pub struct MediaAppended {
    /// It is no media of the right kind; what came before the damage is there.
    pub damaged: bool,
    /// Of an initialisation segment, if there was one: the duration, infinite
    /// if it does not say.
    pub duration: Option<f64>,
    /// `timestampOffset` now.
    pub offset: f64,
    /// The end of the last sample of the buffer.
    pub end: f64,
    /// Whether it has pictures.
    pub has_video: bool,
    /// Whether it has sound.
    pub has_audio: bool,
}

/// How much a player has at the current position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaReadiness {
    /// Not even that moment, but size and duration.
    Metadata = 1,
    /// That moment and no more.
    CurrentData = 2,
    /// Some more: it can play.
    FutureData = 3,
    /// It will probably play to the end without a pause.
    EnoughData = 4,
}

/// Why playing has failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaFailure {
    /// The connection broke.
    Network = 2,
    /// The content is damaged.
    Decode = 3,
    /// It is of a kind that cannot be played.
    NotSupported = 4,
}

/// What has happened in a player, for [`JsRuntime::media_update`]. Times are in
/// seconds.
#[derive(Clone, Debug, PartialEq)]
pub enum MediaUpdate {
    /// Duration and size are known. Comes first. The duration of a stream
    /// without an end is infinite, the size of audio is 0 by 0.
    Metadata {
        /// How long it is.
        duration: f64,
        /// Width and height in CSS pixels.
        size: (u32, u32),
    },
    /// More or less is there than before. While it plays, less than
    /// [`MediaReadiness::FutureData`] means that it had to stop.
    Ready(MediaReadiness),
    /// Another picture is shown. Costs nothing if script does not ask for that.
    Frame {
        /// Where it is in the film, in seconds.
        at: f64,
        /// Its size in pixels.
        size: (u32, u32),
        /// How many there have been.
        count: u32,
    },
    /// Where it is, while it plays; about four times a second will do.
    Time(f64),
    /// The duration is another one.
    Duration(f64),
    /// The size is another one.
    Size(u32, u32),
    /// The ranges that are loaded, in order.
    Buffered(Vec<(f64, f64)>),
    /// The ranges it can seek to. Without it, that is everything.
    Seekable(Vec<(f64, f64)>),
    /// It loads nothing for now.
    Idle,
    /// It loads again.
    Loading,
    /// It would load, but nothing comes.
    Stalled,
    /// It is where the last [`JsHost::media_seek`](crate::JsHost::media_seek)
    /// wanted it, or as near as possible. Say nothing about earlier ones.
    Seeked(f64),
    /// It has played to the end. With `loop`, a seek to 0 follows.
    Ended,
    /// It goes no further. The player is closed.
    Failed(MediaFailure, String),
}

/// What the user does with the controls that the browser shows, for
/// [`JsRuntime::media_control`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MediaControl {
    /// Load what the markup says.
    Load,
    /// Play, whatever the policy for autoplay says.
    Play,
    /// Pause.
    Pause,
    /// Go to this second.
    Seek(f64),
    /// Between 0 and 1.
    Volume(f64),
    /// Without sound, or with.
    Muted(bool),
    /// The user chose picture-in-picture in the media menu.
    Picture(u32),
}

/// Whether the page says that it plays.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MediaPlayback {
    /// It says nothing: go by the elements.
    #[default]
    None,
    /// `paused`
    Paused,
    /// `playing`
    Playing,
}

/// A picture of what plays.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MediaArtwork {
    /// The absolute URL.
    pub url: String,
    /// As in `<link sizes>`.
    pub sizes: String,
    /// The type, or empty.
    pub mime: String,
}

/// What the page says in `navigator.mediaSession`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MediaSessionInfo {
    /// The title.
    pub title: String,
    /// The artist.
    pub artist: String,
    /// The album.
    pub album: String,
    /// Pictures of different sizes.
    pub artwork: Vec<MediaArtwork>,
    /// Whether it plays.
    pub playback: MediaPlayback,
    /// The actions it handles, by their names in the standard, such as
    /// `nexttrack`: see [`JsRuntime::media_session_action`].
    pub actions: Vec<String>,
    /// Duration, rate and position, if it tells.
    pub position: Option<[f64; 3]>,
}

/// The players of a document, and the pictures that script waits for.
#[derive(Default)]
pub(crate) struct Players {
    /// In opening order, with the last frame count even without a callback.
    open: Vec<(MediaId, v8::Weak<v8::Object>, u32)>,
    pictures: HashSet<NodeId>,
    /// Those whose next picture script waits for.
    films: HashSet<MediaId>,
    /// With the first context or buffer of Web Audio.
    pub audio: Option<Box<crate::audio::Audio>>,
    /// With the first `RTCPeerConnection` that does something.
    pub calls: Option<Box<crate::calls::Calls>>,
    /// With the first look at the devices.
    pub tracks: Option<Box<crate::capture::Tracks>>,
}

/// Ends all. The host is told, as it lives on when a document is replaced.
pub(crate) fn clear(shared: &Shared) {
    let players = std::mem::take(&mut *shared.players.borrow_mut());
    for (id, _, _) in players.open {
        shared.host.borrow_mut().media_close(id);
    }
}

/// Ends those whose element is gone.
pub(crate) fn sweep(shared: &Shared) {
    let mut gone = Vec::new();
    if let Some(audio) = &mut shared.players.borrow_mut().audio {
        audio.sweep();
    }
    shared.players.borrow_mut().open.retain(|(id, element, _)| {
        let there = !element.is_empty();
        if !there {
            gone.push(*id);
        }
        there
    });
    for id in gone {
        shared.host.borrow_mut().media_close(id);
    }
}

/// What a `blob:` URL stands for in the current document.
pub(crate) fn blob_of(scope: &mut v8::PinScope, url: &str) -> Option<BlobData> {
    url.starts_with("blob:").then(|| find_blob(scope, url))?
}

/// Whether [`source_set`] is to be told of an attribute.
#[inline]
pub(crate) fn is_source(tag: Option<Atom>, name: Atom) -> bool {
    match tag {
        Some(atoms::VIDEO | atoms::AUDIO) => {
            matches!(name, atoms::SRC | atoms::AUTOPLAY | atoms::PRELOAD | atoms::MUTED)
        }
        Some(atoms::IMG | atoms::IFRAME) => matches!(name, atoms::SRC | atoms::SRCSET),
        _ => false,
    }
}

/// Tells the host which nodes are gone, before it hears of one that may have the
/// id of another. Called with nothing borrowed.
pub(crate) fn tell_freed(shared: &Shared) {
    let freed = std::mem::take(&mut shared.state.borrow_mut().mutations.freed);
    if !freed.is_empty() {
        shared.host.borrow_mut().nodes_freed(&freed);
    }
}

/// Script has set a source or a media loading attribute. Called with
/// nothing borrowed.
pub(crate) fn source_set(scope: &mut v8::PinScope, node: NodeId, name: Atom) {
    let shared = ffi::shared(scope);
    let (tag, windowless) = {
        let state = shared.state.borrow();
        (state.doc.tag(node), state.is_windowless(node))
    };
    match tag {
        Some(atoms::IFRAME) => {
            let state = &mut *shared.state.borrow_mut();
            if name == atoms::SRC && state.is_connected(node) {
                let mut host = shared.host.borrow_mut();
                host.frame_source_set(&state.view(), node);
            }
        }
        Some(atoms::IMG) => {
            crate::canvas::picture_leaves(scope, node);
            tell_freed(shared);
            let url = {
                let state = &mut *shared.state.borrow_mut();
                let src = state.doc.attr(node, atoms::SRC).map(str::to_owned);
                let url = src.filter(|s| !s.is_empty());
                url.and_then(|s| state.resolve(&s).map(String::from))
            };
            let request = ImageRequest {
                element: node,
                blob: url.as_deref().and_then(|url| blob_of(scope, url)),
                url: url.unwrap_or_default(),
            };
            let taken = !windowless && {
                let state = &mut *shared.state.borrow_mut();
                let mut host = shared.host.borrow_mut();
                host.load_image(&state.view(), request)
            };
            let waited = {
                let pictures = &mut shared.players.borrow_mut().pictures;
                if taken {
                    pictures.insert(node)
                } else {
                    pictures.remove(&node)
                }
            };
            if taken || waited {
                let args = [Arg::Node(node), Arg::Flag(taken)];
                crate::events::call_prelude(scope, Call::PictureAsked, &args);
            }
        }
        Some(atoms::VIDEO | atoms::AUDIO) if !windowless && name != atoms::SRCSET => {
            let change = match name {
                atoms::AUTOPLAY => 1.0,
                atoms::PRELOAD => 2.0,
                atoms::MUTED => 3.0,
                _ => 0.0,
            };
            crate::events::call_prelude(scope, Call::MediaSource, &[Arg::Node(node), Arg::Number(change)]);
        }
        _ => {}
    }
}

impl JsRuntime {
    /// The picture of an `<img>` is there, or cannot be had: settles
    /// `decode()` and fires `load` or `error`. Call it for the last request of
    /// [`JsHost::load_image`](crate::JsHost::load_image), and in the same way
    /// for pictures of the markup.
    pub fn image_done(&mut self, element: NodeId, loaded: bool) {
        let waits = self.shared().players.borrow_mut().pictures.remove(&element);
        if waits {
            let args = [Arg::Node(element), Arg::Flag(loaded)];
            self.call_host(Call::PictureDone, &args);
        } else {
            self.dispatch_event(element, if loaded { "load" } else { "error" }, false);
        }
    }

    /// What a `blob:` URL of this document or of its workers stands for, for
    /// what the host loads itself: pictures of the markup, backgrounds, frames.
    pub fn blob(&mut self, url: &str) -> Option<BlobData> {
        if !self.has_context() {
            return None;
        }
        self.with_scope(|scope| blob_of(scope, url))
    }

    /// Tells an `<audio>` or `<video>` what has happened in its player, which
    /// fires the events that follow, in tasks. Nothing happens if the player
    /// is closed.
    pub fn media_update(&mut self, id: MediaId, update: &MediaUpdate) {
        let (what, numbers, message) = match update {
            MediaUpdate::Metadata { duration, size } => {
                (0, vec![*duration, size.0.into(), size.1.into()], None)
            }
            MediaUpdate::Frame { at, size, count } => {
                // Once for each time that it is asked for.
                let mut players = self.shared().players.borrow_mut();
                let Some(player) = players.open.iter_mut().find(|p| p.0 == id) else {
                    return;
                };
                player.2 = *count;
                if !players.films.remove(&id) {
                    return;
                }
                (11, vec![*at, size.0.into(), size.1.into(), (*count).into()], None)
            }
            MediaUpdate::Ready(ready) => (1, vec![f64::from(*ready as u8)], None),
            MediaUpdate::Time(at) => (2, vec![*at], None),
            MediaUpdate::Duration(duration) => (3, vec![*duration], None),
            MediaUpdate::Size(width, height) => (4, vec![(*width).into(), (*height).into()], None),
            MediaUpdate::Buffered(ranges) => (5, flat(ranges), None),
            MediaUpdate::Seekable(ranges) => (6, flat(ranges), None),
            MediaUpdate::Idle => (7, vec![0.0], None),
            MediaUpdate::Loading => (7, vec![1.0], None),
            MediaUpdate::Stalled => (7, vec![2.0], None),
            MediaUpdate::Seeked(at) => (8, vec![*at], None),
            MediaUpdate::Ended => (9, vec![], None),
            MediaUpdate::Failed(why, message) => {
                (10, vec![f64::from(*why as u8)], Some(message.as_str()))
            }
        };
        let players = &self.shared().players;
        if players.borrow().open.iter().all(|p| p.0 != id) {
            return;
        }
        let mut args = vec![Arg::Player(id), Arg::Number(what.into())];
        args.extend(numbers.into_iter().map(Arg::Number));
        args.extend(message.map(Arg::Text));
        self.call_host(Call::MediaUpdate, &args);
    }

    /// Does with an `<audio>` or `<video>` what the user wants. Script does not
    /// see an element of the markup that it never touches: call this with
    /// [`MediaControl::Load`] for those that are to load or to play by
    /// themselves.
    pub fn media_control(&mut self, element: NodeId, control: MediaControl) {
        let tag = self.with_document(|doc| doc.tag(element));
        if !matches!(tag, Some(atoms::VIDEO | atoms::AUDIO)) {
            return;
        }
        let (what, value) = match control {
            MediaControl::Load => (0, Arg::Nothing),
            MediaControl::Play => (1, Arg::Nothing),
            MediaControl::Pause => (2, Arg::Nothing),
            MediaControl::Seek(at) => (3, Arg::Number(if at.is_finite() { at } else { 0.0 })),
            MediaControl::Volume(v) => (4, Arg::Number(v.clamp(0.0, 1.0))),
            MediaControl::Muted(muted) => (5, Arg::Flag(muted)),
            MediaControl::Picture(ticket) => (6, Arg::Number(ticket.into())),
        };
        if matches!(control, MediaControl::Volume(v) if v.is_nan()) {
            return;
        }
        let args = [Arg::Node(element), Arg::Number(what.into()), value];
        self.call_host(Call::MediaControl, &args);
    }

    /// Calls what the page has given `navigator.mediaSession` for an action,
    /// such as `nexttrack`. `time` is that of `seekto`, `offset` that of
    /// `seekforward` and `seekbackward`, in seconds. Returns whether there was
    /// a handler; else the browser does it with the elements that play.
    pub fn media_session_action(
        &mut self,
        action: &str,
        time: Option<f64>,
        offset: Option<f64>,
    ) -> bool {
        if !self.has_context() {
            return false;
        }
        let args = [
            Arg::Text(action),
            time.map_or(Arg::Nothing, Arg::Number),
            offset.map_or(Arg::Nothing, Arg::Number),
        ];
        self.call_host(Call::SessionAction, &args).is_true()
    }

    /// Calls a function of `bootstrap.list`, which the startup snapshot holds
    /// ready: see [the crate's documentation](crate#bootstrap). Call it before
    /// any script of the page, once for each document that needs it.
    ///
    /// # Errors
    ///
    /// If there is no such function, or it throws.
    pub fn bootstrap(&mut self, name: &str, args: &[JsValue]) -> Result<JsValue, crate::JsError> {
        self.bootstrap_then(name, args, false)
    }

    /// The same as a task of its own: what waits for a promise that it has settled runs at the end.
    ///
    /// # Errors
    ///
    /// As [`bootstrap`](Self::bootstrap).
    pub fn bootstrap_task(&mut self, name: &str, args: &[JsValue]) -> Result<JsValue, crate::JsError> {
        self.bootstrap_then(name, args, true)
    }

    fn bootstrap_then(&mut self, name: &str, args: &[JsValue], task: bool) -> Result<JsValue, crate::JsError> {
        if !crate::runtime::BOOTSTRAPS.contains(&name) {
            let why = format!("there is no bootstrap function '{name}'");
            return Err(crate::JsError::new(crate::JsErrorKind::Config, why));
        }
        self.with_scope(|scope| {
            let hook = ffi::shared(scope).state.borrow().hooks.host.clone();
            let which = [
                v8::Integer::new(scope, Call::Bootstrap as i32).into(),
                js_str(scope, name).into(),
            ];
            let list: Vec<_> = args.iter().map(|a| from_value(scope, a)).collect();
            v8::tc_scope!(let tc, scope);
            let this = v8::undefined(tc).into();
            // Called from here, as nobody else has to see the arguments.
            let result = hook
                .and_then(|hook| v8::Local::new(tc, hook).call(tc, this, &which))
                .and_then(|f| v8::Local::<v8::Function>::try_from(f).ok())
                .and_then(|f| f.call(tc, this, &list));
            let result = match result {
                Some(value) => Ok(crate::runtime::to_value(tc, value)),
                None => Err(crate::event_loop::caught(tc).error),
            };
            if task {
                crate::event_loop::checkpoint(tc);
            }
            result
        })
    }
}

/// The value for script. One that is no primitive is given as its text.
fn from_value<'s>(scope: &v8::PinScope<'s, '_>, value: &JsValue) -> v8::Local<'s, v8::Value> {
    match value {
        JsValue::Undefined => v8::undefined(scope).into(),
        JsValue::Null => v8::null(scope).into(),
        JsValue::Bool(b) => v8::Boolean::new(scope, *b).into(),
        JsValue::Number(n) => v8::Number::new(scope, *n).into(),
        JsValue::String(s) | JsValue::Other(s) => js_str(scope, s).into(),
    }
}

/// `tellHost(name, ...values)`, for the functions of `bootstrap.list`: see
/// [`JsHost::told`](crate::JsHost::told). It is about the document of the first
/// node among the values, which script may have taken from another one.
pub(crate) fn tell_host(scope: Scope, args: Args, mut rv: Ret) {
    let Some(name) = to_text(scope, args.get(0)) else {
        return;
    };
    let values: Vec<_> = (1..args.length()).map(|i| args.get(i)).collect();
    let tell = |scope: &mut v8::PinScope| {
        let told: Vec<HostArg> = values
            .iter()
            .map(|&value| match node_arg(scope, value) {
                Some(node) => HostArg::Node(node),
                None => match crate::runtime::to_value(scope, value) {
                    // A node of a third document, or no node at all.
                    JsValue::Other(_) => HostArg::Value(JsValue::Null),
                    value => HostArg::Value(value),
                },
            })
            .collect();
        let shared = ffi::shared(scope);
        let state = &mut *shared.state.borrow_mut();
        shared.host.borrow_mut().told(&state.view(), &name, &told)
    };
    let answer = crate::frames::about_node(scope, &values, tell);
    if let Some(answer) = answer {
        rv.set(from_value(scope, &answer));
    }
}

fn flat(ranges: &[(f64, f64)]) -> Vec<f64> {
    ranges.iter().flat_map(|&(from, to)| [from, to]).collect()
}

/// The element of a player, `None` if script has lost it.
pub(crate) fn element_of<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    id: MediaId,
) -> Option<v8::Local<'s, v8::Object>> {
    let players = ffi::shared(scope).players.borrow();
    let (_, element, _) = players.open.iter().find(|p| p.0 == id)?;
    element.to_local(scope)
}

// ----- functions for the prelude -----

/// `player(0, img, wait)`: 0 if the host does not say, else as in
/// [`ImageState`]. With `wait`, the prelude wants to hear of the end.
fn image_state(scope: Scope, args: Args, mut rv: Ret) {
    let Some(node) = node_arg(scope, args.get(1)) else {
        return;
    };
    let shared = ffi::shared(scope);
    tell_freed(shared);
    let (state, windowless) = {
        let state = &mut *shared.state.borrow_mut();
        let mut host = shared.host.borrow_mut();
        (host.image_state(&state.view(), node), state.is_windowless(node))
    };
    // Without a window it never comes, and nobody is to think that it has.
    let state = state.or(windowless.then_some(ImageState::Loading));
    if args.get(2).is_true() && !windowless {
        shared.players.borrow_mut().pictures.insert(node);
    }
    rv.set_uint32(state.map_or(0, |s| s as u32));
}

/// `player(1, element, url, type, preload, bytes, feeds)`: the number of a
/// player, or 0 if the host cannot play it.
fn open(scope: Scope, args: Args, mut rv: Ret) {
    rv.set_uint32(0);
    let Ok(element) = v8::Local::<v8::Object>::try_from(args.get(1)) else {
        return;
    };
    let (Some(url), Some(mime)) = (to_text(scope, args.get(2)), to_text(scope, args.get(3))) else {
        return;
    };
    let blob = match v8::Local::<v8::ArrayBufferView>::try_from(args.get(5)) {
        Ok(view) => {
            let mut bytes = vec![0; view.byte_length()];
            view.copy_contents(&mut bytes);
            Some(BlobData {
                mime: mime.clone(),
                bytes,
                maker: BlobMaker::Document,
            })
        }
        Err(_) if args.get(6).is_true() || args.get(7).is_true() => None,
        Err(_) => blob_of(scope, &url),
    };
    let feeds = args.get(6).is_true();
    if blob.is_none() && !feeds && url.starts_with("blob:") {
        return;
    }
    // Nothing may be borrowed: it can be an object of the page.
    let preload = match args.get(4).uint32_value(scope) {
        Some(0) => MediaPreload::None,
        Some(2) => MediaPreload::Auto,
        _ => MediaPreload::Metadata,
    };
    let Some(node) = node_arg(scope, args.get(1)) else {
        return;
    };
    static LAST: AtomicU32 = AtomicU32::new(0);
    let id = MediaId(LAST.fetch_add(1, Ordering::Relaxed) + 1);
    let shared = ffi::shared(scope);
    let state = &mut *shared.state.borrow_mut();
    let cross_origin = state.doc.attr_by_name(node, "crossorigin");
    let request = MediaRequest {
        id,
        element: node,
        url,
        blob,
        mime,
        cross_origin: cross_origin.map(str::to_owned),
        preload,
        feeds,
        live: args.get(7).is_true(),
    };
    if shared.host.borrow_mut().media_open(&state.view(), request) {
        let element = v8::Weak::new(scope, element);
        shared.players.borrow_mut().open.push((id, element, 0));
        rv.set_uint32(id.0);
    }
}

/// `player(what, id, …)`: 6 closes, 7 plays, 8 pauses, 9 seeks to a time, 10
/// sets the rate and whether the pitch stays, 11 the volume, 14 asks for the next picture,
/// 15 reads the number shown.
fn command(scope: Scope, args: Args, mut rv: Ret) {
    let id = MediaId(args.get(1).uint32_value(scope).unwrap_or(0));
    let value = args.get(2).number_value(scope).unwrap_or(0.0);
    let what = args.get(0).uint32_value(scope);
    let shared = ffi::shared(scope);
    {
        let players = &mut shared.players.borrow_mut().open;
        let Some(at) = players.iter().position(|p| p.0 == id) else {
            return;
        };
        if what == Some(15) {
            return rv.set_uint32(players[at].2);
        }
        if what == Some(6) {
            players.remove(at);
        }
    }
    if let Some(6 | 14) = what {
        let films = &mut shared.players.borrow_mut().films;
        let _ = if what == Some(14) { films.insert(id) } else { films.remove(&id) };
    }
    let mut host = shared.host.borrow_mut();
    match what {
        Some(6) => host.media_close(id),
        Some(7) => host.media_play(id),
        Some(8) => host.media_pause(id),
        Some(9) => host.media_seek(id, value),
        Some(10) => host.media_rate(id, value, args.get(3).is_true()),
        Some(11) => host.media_volume(id, value),
        _ => {}
    }
}

/// Whether the host has a `MediaSource`.
pub(crate) fn feeds(shared: &Shared) -> bool {
    if let Some(inside) = &shared.inside {
        return inside.feeds;
    }
    let film = "video/mp4; codecs=\"avc1.42E01E\"";
    let host = shared.host.try_borrow_mut();
    host.is_ok_and(|mut host| host.media_source_supports(film))
}

/// The most that one call appends.
const MAX_APPEND: usize = 64 << 20;

/// `player(12, id, what, …)`: a [`SourceOrder`] for a player, by the numbers
/// below. The answer is `true`, `false` if it is refused, `null` if there is no
/// room, a number, or a list.
fn source(scope: Scope, args: Args, mut rv: Ret) {
    let id = MediaId(args.get(1).uint32_value(scope).unwrap_or(0));
    let what = args.get(2).uint32_value(scope).unwrap_or(u32::MAX);
    let buffer = args.get(3).uint32_value(scope).unwrap_or(0);
    let number = |scope: &mut v8::PinScope, i| args.get(i).number_value(scope).unwrap_or(0.0);
    let order = match what {
        0 => SourceOrder::Add(to_text(scope, args.get(3)).unwrap_or_default()),
        1 => {
            let Ok(view) = v8::Local::<v8::ArrayBufferView>::try_from(args.get(4)) else {
                return;
            };
            let len = view.byte_length();
            let mut bytes = Vec::new();
            if len > MAX_APPEND || bytes.try_reserve_exact(len).is_err() {
                return rv.set_null();
            }
            bytes.resize(len, 0);
            view.copy_contents(&mut bytes);
            let at = number(scope, 5);
            SourceOrder::Append { buffer, bytes, at }
        }
        2 => {
            let (from, to) = (number(scope, 4), number(scope, 5));
            SourceOrder::Remove { buffer, from, to }
        }
        3 => SourceOrder::Reset(buffer),
        4 => SourceOrder::Retype(buffer, to_text(scope, args.get(4)).unwrap_or_default()),
        5 => {
            let offset = number(scope, 4);
            let sequence = args.get(5).is_true();
            let window = (number(scope, 6), number(scope, 7));
            SourceOrder::Set(buffer, BufferSettings { offset, sequence, window })
        }
        6 => SourceOrder::Buffered(buffer),
        7 => SourceOrder::Drop(buffer),
        8 => SourceOrder::Duration(number(scope, 3)),
        9 => SourceOrder::Ended(args.get(3).is_true()),
        _ => return,
    };
    let answer = ffi::shared(scope).host.borrow_mut().media_source(id, order);
    match answer {
        SourceAnswer::Done => rv.set_bool(true),
        SourceAnswer::Refused => rv.set_bool(false),
        SourceAnswer::Full => rv.set_null(),
        SourceAnswer::Buffer(n) => rv.set_uint32(n),
        SourceAnswer::Ranges(ranges) => {
            let list: Vec<v8::Local<v8::Value>> =
                flat(&ranges).into_iter().map(|n| v8::Number::new(scope, n).into()).collect();
            rv.set(v8::Array::new_with_elements(scope, &list).into());
        }
        SourceAnswer::Appended(done) => {
            let list: [v8::Local<v8::Value>; 6] = [
                v8::Boolean::new(scope, done.damaged).into(),
                match done.duration {
                    Some(duration) => v8::Number::new(scope, duration).into(),
                    None => v8::null(scope).into(),
                },
                v8::Number::new(scope, done.offset).into(),
                v8::Number::new(scope, done.end).into(),
                v8::Boolean::new(scope, done.has_video).into(),
                v8::Boolean::new(scope, done.has_audio).into(),
            ];
            rv.set(v8::Array::new_with_elements(scope, &list).into());
        }
    }
}

/// `player(13, type)`: `MediaSource.isTypeSupported`.
fn source_support(scope: Scope, args: Args, mut rv: Ret) {
    let mime = to_text(scope, args.get(1)).unwrap_or_default();
    let host = &ffi::shared(scope).host;
    rv.set_bool(host.borrow_mut().media_source_supports(&mime));
}

/// `player(2, type)`: 0 if it cannot be played, 1 for maybe, 2 for probably.
fn support(scope: Scope, args: Args, mut rv: Ret) {
    let Some(mime) = to_text(scope, args.get(1)) else {
        return;
    };
    let support = ffi::shared(scope).host.borrow_mut().can_play_type(&mime);
    rv.set_uint32(support as u32);
}

/// `player(3, element, silent)`: whether it may start by itself.
fn may_play(scope: Scope, args: Args, mut rv: Ret) {
    let Some(node) = node_arg(scope, args.get(1)) else {
        return;
    };
    let shared = ffi::shared(scope);
    let now = shared.now();
    let state = &mut *shared.state.borrow_mut();
    let gesture = state.live.activation(now).0;
    let mut host = shared.host.borrow_mut();
    rv.set_bool(host.media_may_play(&state.view(), node, args.get(2).is_true(), gesture));
}

/// `player(4, title, artist, album, artwork, playback, actions, position)`
fn session(scope: Scope, args: Args, _rv: Ret) {
    let list = |scope: &mut v8::PinScope, i| -> Vec<String> {
        let Ok(list) = v8::Local::<v8::Array>::try_from(args.get(i)) else {
            return Vec::new();
        };
        let items = (0..list_length(list)).filter_map(|i| list.get_index(scope, i));
        items
            .collect::<Vec<_>>()
            .into_iter()
            .filter_map(|v| to_text(scope, v))
            .collect()
    };
    let text = |scope: &mut v8::PinScope, i| to_text(scope, args.get(i)).unwrap_or_default();
    let artwork = list(scope, 4);
    let position = list(scope, 7);
    let position: Vec<f64> = position.iter().filter_map(|n| n.parse().ok()).collect();
    let info = MediaSessionInfo {
        title: text(scope, 1),
        artist: text(scope, 2),
        album: text(scope, 3),
        artwork: artwork
            .chunks_exact(3)
            .map(|a| MediaArtwork {
                url: a[0].clone(),
                sizes: a[1].clone(),
                mime: a[2].clone(),
            })
            .collect(),
        playback: match args.get(5).uint32_value(scope) {
            Some(1) => MediaPlayback::Paused,
            Some(2) => MediaPlayback::Playing,
            _ => MediaPlayback::None,
        },
        actions: list(scope, 6),
        position: position.try_into().ok(),
    };
    ffi::shared(scope).host.borrow_mut().media_session(&info);
}

/// `player(5)`: the text of `document.referrer`.
fn referrer(scope: Scope, _args: Args, mut rv: Ret) {
    let shared = ffi::shared(scope);
    let told = shared.host.borrow_mut().referrer();
    let text = told.unwrap_or_else(|| crate::frames::referrer(shared));
    rv.set(js_str(scope, &text).into());
}

/// `player(what, …)`. One function, as each takes memory on every page.
fn player(scope: Scope, args: Args, rv: Ret) {
    match args.get(0).uint32_value(scope) {
        Some(0) => image_state(scope, args, rv),
        Some(1) => open(scope, args, rv),
        Some(2) => support(scope, args, rv),
        Some(3) => may_play(scope, args, rv),
        Some(4) => session(scope, args, rv),
        Some(5) => referrer(scope, args, rv),
        Some(12) => source(scope, args, rv),
        Some(13) => source_support(scope, args, rv),
        _ => command(scope, args, rv),
    }
}

pub(crate) fn natives_into(s: &v8::PinScope<'_, '_, ()>, natives: Natives) {
    add_native(s, natives, "player", player);
}
