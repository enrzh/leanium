//! Pictures that script loads, audio and video, what the page says it plays,
//! storage that frames share, and functions in the startup snapshot.

#[macro_use]
mod common;

use std::cell::RefCell;
use std::rc::Rc;

use common::{check, page, run};
use lean_dom::NodeId;
use lean_js::{
    DomView, FrameId, FrameInit, HostArg, ImageRequest, ImageState, JsConfig, JsHost, JsRuntime, JsValue, LogLevel, MediaControl,
    MediaFailure, MediaId, MediaPlayback, MediaPreload, MediaReadiness, MediaRequest, MediaSessionInfo, MediaSupport,
    MediaAppended, MediaUpdate, SourceAnswer, SourceOrder,
};

const PAGE: &str = "https://example.com/a/b#top";

#[derive(Default)]
struct Told {
    now: f64,
    images: Vec<ImageRequest>,
    states: Vec<(NodeId, ImageState)>,
    refuses: bool,
    frames: Vec<NodeId>,
    players: Vec<MediaRequest>,
    commands: Vec<String>,
    private: Vec<String>,
    silent_only: bool,
    session: Option<MediaSessionInfo>,
    picture: Option<(NodeId, u32)>,
}

#[derive(Clone, Default)]
struct Host(Rc<RefCell<Told>>);

impl JsHost for Host {
    no_trusted_types!();
    fn log(&mut self, _: LogLevel, _: &str) {}
    fn told(&mut self, view: &DomView, name: &str, values: &[HostArg]) -> JsValue {
        let mut told = self.0.borrow_mut();
        let show = |v: &HostArg| match v {
            HostArg::Node(n) => format!("<{}>", view.document.tag_name(*n).unwrap_or("?")),
            HostArg::Value(v) => v.to_string(),
        };
        let values: Vec<_> = values.iter().map(show).collect();
        told.private.push(format!("{name}: {}", values.join(",")));
        JsValue::Number(told.private.len() as f64)
    }
    fn uncaught(&mut self, error: &lean_js::JsError) {
        panic!("{error}");
    }
    fn now(&mut self) -> f64 {
        self.0.borrow().now
    }
    fn load_image(&mut self, _: &DomView, request: ImageRequest) -> bool {
        let mut told = self.0.borrow_mut();
        told.images.push(request);
        !told.refuses
    }
    fn image_state(&mut self, _: &DomView, node: NodeId) -> Option<ImageState> {
        let told = self.0.borrow();
        told.states.iter().find(|s| s.0 == node).map(|s| s.1)
    }
    fn image_size(&mut self, _: NodeId) -> Option<(u32, u32)> {
        None
    }
    fn frame_source_set(&mut self, _: &DomView, element: NodeId) {
        self.0.borrow_mut().frames.push(element);
    }
    fn match_media(&mut self, query: &str) -> bool {
        query == "(min-width: 1px)"
    }
    fn can_play_type(&mut self, mime: &str) -> MediaSupport {
        match mime {
            "video/mp4" => MediaSupport::Maybe,
            m if m.starts_with("video/mp4") => MediaSupport::Probably,
            _ => MediaSupport::No,
        }
    }
    fn media_may_play(&mut self, _: &DomView, _: NodeId, silent: bool, _: bool) -> bool {
        silent || !self.0.borrow().silent_only
    }
    fn ask_permission(&mut self, _: u32, ask: lean_js::PermissionAsk) -> bool {
        let lean_js::PermissionAsk::MenuPicture(node, ticket) = ask else {
            return false;
        };
        self.0.borrow_mut().picture = Some((node, ticket));
        true
    }
    fn media_open(&mut self, _: &DomView, request: MediaRequest) -> bool {
        let plays = !request.url.ends_with(".bad");
        self.0.borrow_mut().players.push(request);
        plays
    }
    fn worker_script(&mut self, request: &lean_js::WorkerRequest) -> Result<(), String> {
        if request.known {
            Ok(())
        } else {
            Err("only blob workers".into())
        }
    }
    fn media_source_supports(&mut self, mime: &str) -> bool {
        mime == "audio/mpeg" || mime.starts_with("video/mp4; codecs=")
    }
    // What the first byte says is what comes of it.
    fn media_source(&mut self, id: MediaId, order: SourceOrder) -> SourceAnswer {
        self.tell(id, &format!("{order:?}"));
        let done = |damaged, duration, end| {
            SourceAnswer::Appended(MediaAppended { damaged, duration, offset: 0.0, end, has_video: true, has_audio: false })
        };
        match order {
            SourceOrder::Add(_) => SourceAnswer::Buffer(5),
            SourceOrder::Append { bytes, .. } => match bytes[0] {
                0 => done(false, Some(10.0), 0.0),
                1 => SourceAnswer::Full,
                2 => done(true, None, 0.0),
                _ => done(false, None, 12.0),
            },
            SourceOrder::Buffered(_) => SourceAnswer::Ranges(vec![(0.0, 4.0)]),
            _ => SourceAnswer::Done,
        }
    }
    fn media_play(&mut self, id: MediaId) {
        self.tell(id, "play");
    }
    fn media_pause(&mut self, id: MediaId) {
        self.tell(id, "pause");
    }
    fn media_seek(&mut self, id: MediaId, seconds: f64) {
        self.tell(id, &format!("seek {seconds}"));
    }
    fn media_rate(&mut self, id: MediaId, rate: f64, keeps_pitch: bool) {
        self.tell(id, &format!("rate {rate} {keeps_pitch}"));
    }
    fn media_volume(&mut self, id: MediaId, volume: f64) {
        self.tell(id, &format!("volume {volume}"));
    }
    fn media_close(&mut self, id: MediaId) {
        self.tell(id, "close");
    }
    fn media_session(&mut self, info: &MediaSessionInfo) {
        self.0.borrow_mut().session = Some(info.clone());
    }
}

impl Host {
    fn tell(&self, id: MediaId, what: &str) {
        let mut told = self.0.borrow_mut();
        let at = told.players.iter().position(|p| p.id == id).unwrap();
        told.commands.push(format!("{at} {what}"));
    }
    fn commands(&self) -> String {
        std::mem::take(&mut self.0.borrow_mut().commands).join(",")
    }
    fn last(&self) -> MediaId {
        self.0.borrow().players.last().unwrap().id
    }
}

fn open(html: &str) -> (JsRuntime, Host) {
    let host = Host::default();
    let doc = lean_dom::parse_html(html.as_bytes(), None);
    let js = JsRuntime::new(JsConfig::default(), Box::new(host.clone()), doc, PAGE).unwrap();
    (js, host)
}

fn tag(js: &JsRuntime, name: &str) -> NodeId {
    js.with_document(|d| d.descendants(d.root()).find(|&n| d.tag_name(n) == Some(name)).unwrap())
}

/// Everything that is due, then what `log` holds, which is emptied.
fn log(js: &mut JsRuntime) -> String {
    js.run_until_idle(std::time::Duration::from_secs(5));
    run(js, "log.splice(0).join()")
}

/// A page with an element `v` whose events go to `log`.
fn player(html: &str) -> (JsRuntime, Host) {
    let (mut js, host) = open(html);
    let source = "var log = [], v = document.querySelector('video,audio') ?? document.createElement('video');
        for (const t of 'abort emptied loadstart suspend progress stalled durationchange loadedmetadata loadeddata canplay canplaythrough play playing pause waiting seeking seeked timeupdate ended ratechange volumechange resize error'.split(' '))
          v.addEventListener(t, (e) => log.push(e.type));
        var settle = (p) => p.then(() => log.push('ok'), (e) => log.push(e.name)); 0";
    assert_eq!(run(&mut js, source), "0");
    (js, host)
}

const METADATA: MediaUpdate = MediaUpdate::Metadata { duration: 10.0, size: (320, 200) };

fn ready(js: &mut JsRuntime, id: MediaId) {
    js.media_update(id, &METADATA);
    js.media_update(id, &MediaUpdate::Ready(MediaReadiness::EnoughData));
}

#[test]
fn pictures_come_from_the_host() {
    let (mut js, host) = open("<p>");
    check(
        &mut js,
        &[
            ("var log = [], i = new Image(5, 6); i.complete", "true"),
            ("i.onload = () => log.push('load'); i.onerror = () => log.push('error'); i.src = 'x.png'; i.complete", "false"),
            ("i.naturalWidth", "0"),
            ("i.decode().then(() => log.push('decoded', i.complete)); 0", "0"),
        ],
    );
    let first = host.0.borrow().images[0].clone();
    assert_eq!((first.url.as_str(), &first.blob), ("https://example.com/a/x.png", &None));
    assert_eq!(log(&mut js), "");
    js.image_done(first.element, true);
    assert_eq!(log(&mut js), "load,decoded,true");

    // The same picture again, then another one instead.
    run(&mut js, "i.setAttribute('src', 'x.png'); i.decode().catch((e) => log.push(e.name)); i.srcset = 'y.png 2x'; i.decode().catch((e) => log.push(2, e.name))");
    assert_eq!(host.0.borrow().images.len(), 3);
    assert_eq!(log(&mut js), "EncodingError");
    js.image_done(first.element, false);
    assert_eq!(log(&mut js), "error,2,EncodingError");
    check(&mut js, &[("i.complete + '' + i.naturalWidth", "true0")]);

    // The bytes of a blob are there though its URL is not.
    run(&mut js, "var b = URL.createObjectURL(new Blob(['abc'], { type: 'image/png' })); i.src = b; 0");
    let url = run(&mut js, "b");
    assert_eq!(js.blob(&url).unwrap().bytes, b"abc");
    run(&mut js, "URL.revokeObjectURL(b)");
    assert_eq!(js.blob(&url), None);
    let blob = host.0.borrow().images[3].blob.clone().unwrap();
    assert_eq!((blob.mime.as_str(), blob.bytes.as_slice()), ("image/png", &b"abc"[..]));

    // A host that takes no more of them.
    host.0.borrow_mut().refuses = true;
    run(&mut js, "i.src = 'z.png'");
    assert_eq!(log(&mut js), "load");
}

#[test]
fn pictures_of_the_markup() {
    let (mut js, host) = open("<img src=a.png>");
    let image = tag(&js, "img");
    host.0.borrow_mut().states.push((image, ImageState::Loading));
    run(&mut js, "var log = [], i = document.images[0]; i.onload = () => log.push('load'); i.decode().then(() => log.push('decoded'))");
    check(&mut js, &[("i.complete", "false")]);
    host.0.borrow_mut().states[0].1 = ImageState::Loaded;
    js.image_done(image, true);
    assert_eq!(log(&mut js), "load,decoded");
    host.0.borrow_mut().states[0].1 = ImageState::Broken;
    run(&mut js, "i.decode().catch((e) => log.push(e.name))");
    assert_eq!(log(&mut js), "EncodingError");
}

#[test]
fn without_a_host_nothing_changes() {
    let (mut js, _) = page("<video id=v></video>");
    run(&mut js, "var log = [], i = new Image(); i.onload = () => log.push('load'); i.src = 'a.png'; i.decode().then(() => log.push('decoded'))");
    check(&mut js, &[("i.complete", "true"), ("v.canPlayType('video/mp4')", "")]);
    assert_eq!(log(&mut js), "decoded,load");
    run(&mut js, "v.onerror = () => log.push(v.error.code, v.error.message !== '', v.networkState); v.src = 'a.mp4'; v.play().catch((e) => log.push(e.name))");
    assert_eq!(log(&mut js), "4,true,3,NotSupportedError");
    check(
        &mut js,
        &[("['MediaSource', 'ManagedMediaSource', 'SourceBuffer'].filter((n) => n in window).join()", "")],
    );
}

#[test]
fn frames_that_load_again() {
    let (mut js, host) = open("<iframe src=x></iframe>");
    let frame = tag(&js, "iframe");
    run(&mut js, "var f = document.querySelector('iframe'); f.src = 'x'; f.setAttribute('src', 'x'); f.src = 'y'; f.name = 'n'; f.name = 'n'; document.createElement('iframe').src = ''");
    // Twice what it was and once something new; not for a name, nor for a
    // frame that is in no document.
    assert_eq!(host.0.borrow().frames, [frame, frame, frame]);
}

#[test]
fn picture_menu_does_not_activate_the_document() {
    let (mut js, host) = player("<video src=a.mp4></video>");
    let video = tag(&js, "video");
    run(&mut js, "v.paused");
    let id = host.0.borrow().players[0].id;
    ready(&mut js, id);
    js.media_control(video, MediaControl::Picture(42));
    assert_eq!(host.0.borrow().picture, Some((video, 42)));
    assert_eq!(
        run(&mut js, "navigator.userActivation.hasBeenActive"),
        "false"
    );
    assert!(!js.is_user_activated());
}

#[test]
fn script_hears_of_the_next_picture_if_it_asks() {
    let (mut js, host) = player("<video src=a.mp4></video>");
    // The source is looked at when script asks.
    assert_eq!(run(&mut js, "v.paused"), "true");
    let id = host.0.borrow().players[0].id;
    js.media_update(id, &METADATA);
    log(&mut js);
    let picture = |js: &mut JsRuntime, at: f64, count: u32| {
        js.media_update(id, &MediaUpdate::Frame { at, size: (640, 400), count });
        js.run_animation_frame();
    };
    picture(&mut js, 0.0, 1);
    assert_eq!(
        run(
            &mut js,
            "var quality = v.getVideoPlaybackQuality(); quality.totalVideoFrames"
        ),
        "1"
    );
    run(&mut js, "var seen = (now, m) => log.push([now === m.expectedDisplayTime, m.mediaTime, m.width, m.height, m.presentedFrames].join(' '));
        requestAnimationFrame(() => log.push('frame')); v.requestVideoFrameCallback(seen); v.cancelVideoFrameCallback(v.requestVideoFrameCallback(() => log.push('never')))");
    picture(&mut js, 0.5, 2);
    picture(&mut js, 1.0, 3);
    assert_eq!(
        run(
            &mut js,
            "[quality.totalVideoFrames, v.getVideoPlaybackQuality().totalVideoFrames].join()"
        ),
        "1,3"
    );
    assert_eq!(log(&mut js), "true 0.5 640 400 2,frame");
}

#[test]
fn from_opening_to_the_end() {
    let (mut js, host) = player("<video src=a.mp4></video>");
    check(&mut js, &[("[v.networkState, v.readyState, v.paused, v.duration, v.currentTime, v.preload].join()", "3,0,true,NaN,0,metadata")]);
    assert_eq!(log(&mut js), "loadstart");
    let request = host.0.borrow().players[0].clone();
    assert_eq!((request.url.as_str(), request.preload), ("https://example.com/a/a.mp4", MediaPreload::Metadata));
    let id = request.id;
    js.media_update(id, &METADATA);
    js.media_update(id, &MediaUpdate::Ready(MediaReadiness::CurrentData));
    js.media_update(id, &MediaUpdate::Idle);
    assert_eq!(log(&mut js), "durationchange,resize,loadedmetadata,loadeddata,suspend");
    check(&mut js, &[("[v.networkState, v.readyState, v.duration, v.videoWidth, v.videoHeight, v.seekable.end(0), v.currentSrc].join()", "1,2,10,320,200,10,https://example.com/a/a.mp4")]);

    run(&mut js, "settle(v.play())");
    assert_eq!(host.commands(), "0 play");
    assert_eq!(log(&mut js), "play,waiting");
    js.media_update(id, &MediaUpdate::Buffered(vec![(0.0, 4.0), (5.0, 6.0)]));
    js.media_update(id, &MediaUpdate::Ready(MediaReadiness::EnoughData));
    assert_eq!(log(&mut js), "progress,canplay,playing,ok,canplaythrough");
    for (now, at) in [(1000.0, 1.0), (1100.0, 1.1), (1300.0, 1.3)] {
        host.0.borrow_mut().now = now;
        js.media_update(id, &MediaUpdate::Time(at));
    }
    assert_eq!(log(&mut js), "timeupdate,timeupdate");
    check(
        &mut js,
        &[
            ("[v.currentTime, v.buffered.length, v.buffered.start(1), v.played.end(0), v.buffered instanceof TimeRanges].join()", "1.3,2,5,1.3,true"),
            ("try { v.buffered.start(2) } catch (e) { e.name }", "IndexSizeError"),
        ],
    );
    // Not enough for a moment.
    js.media_update(id, &MediaUpdate::Ready(MediaReadiness::CurrentData));
    js.media_update(id, &MediaUpdate::Ready(MediaReadiness::FutureData));
    assert_eq!(log(&mut js), "timeupdate,waiting,canplay,playing");
    js.media_update(id, &MediaUpdate::Ended);
    assert_eq!(log(&mut js), "timeupdate,pause,ended");
    check(&mut js, &[("[v.ended, v.paused, v.currentTime].join()", "true,true,10")]);

    // Again from the start.
    host.commands();
    run(&mut js, "settle(v.play())");
    assert_eq!(host.commands(), "0 seek 0,0 play");
    js.media_update(id, &MediaUpdate::Seeked(0.0));
    assert_eq!(log(&mut js), "seeking,play,playing,ok,timeupdate,seeked");
}

#[test]
fn what_play_returns() {
    let (mut js, host) = player("<p>");
    run(&mut js, "v.src = 'a.mp4'; settle(v.play()); v.pause()");
    assert_eq!(log(&mut js), "play,waiting,timeupdate,pause,AbortError,loadstart");
    run(&mut js, "settle(v.play()); v.src = 'b.mp4'");
    let got = log(&mut js);
    assert!(got.contains("AbortError") && got.contains("abort,emptied") && got.ends_with("loadstart"), "{got}");
    assert!(host.commands().ends_with("0 close"));
    // The player that is gone has nothing to say.
    let old = host.0.borrow().players[0].id;
    js.media_update(old, &METADATA);
    assert_eq!(log(&mut js), "");

    host.0.borrow_mut().silent_only = true;
    run(&mut js, "settle(v.play())");
    assert_eq!(log(&mut js), "NotAllowedError");
    run(&mut js, "v.muted = true; settle(v.play())");
    ready(&mut js, host.last());
    let got = log(&mut js);
    assert!(got.starts_with("volumechange,play,waiting") && got.ends_with("playing,ok,canplaythrough"), "{got}");
    run(&mut js, "v.src = 'c.bad'; settle(v.play())");
    let got = log(&mut js);
    assert!(got.ends_with("NotSupportedError"), "{got}");
    check(&mut js, &[("v.error.code + ' ' + (v.error instanceof MediaError) + v.networkState", "4 true3")]);
}

#[test]
fn autoplay_loop_and_controls() {
    let (mut js, host) = player("<video src=a.mp4 autoplay loop muted></video>");
    let element = tag(&js, "video");
    js.media_control(element, MediaControl::Load);
    log(&mut js);
    assert_eq!(host.0.borrow().players[0].preload, MediaPreload::Auto);
    assert_eq!(host.commands(), "0 volume 0");
    ready(&mut js, host.last());
    let got = log(&mut js);
    assert!(got.ends_with("canplay,play,playing,canplaythrough"), "{got}");
    assert_eq!(host.commands(), "0 play");
    js.media_update(host.last(), &MediaUpdate::Ended);
    assert_eq!(host.commands(), "0 seek 0");
    js.media_update(host.last(), &MediaUpdate::Seeked(0.0));
    let got = log(&mut js);
    assert!(got.ends_with("seeked") && !got.contains("ended"), "{got}");
    js.media_control(element, MediaControl::Pause);
    js.media_control(element, MediaControl::Muted(false));
    js.media_control(element, MediaControl::Volume(0.5));
    js.media_control(element, MediaControl::Seek(3.0));
    js.media_control(element, MediaControl::Volume(f64::NAN));
    assert_eq!(host.commands(), "0 pause,0 volume 1,0 volume 0.5,0 seek 3");
    host.0.borrow_mut().silent_only = true;
    js.media_control(element, MediaControl::Play);
    assert_eq!(host.commands(), "0 play");
    // Not for other elements.
    let body = tag(&js, "body");
    js.media_control(body, MediaControl::Play);
}

#[test]
fn sources_are_tried_in_turn() {
    let html = "<video><source src=a.ogv type=video/ogg><source><source src=b.bad><source src=c.mp4 type=video/mp4><source src=d></video>";
    let (mut js, host) = player(html);
    run(&mut js, "for (const s of v.children) s.onerror = () => log.push(s.src.slice(-5)); v.load()");
    assert_eq!(log(&mut js), "loadstart,a.ogv,,b.bad");
    assert_eq!(host.0.borrow().players.last().unwrap().mime, "video/mp4");
    // It turns out to be something else.
    js.media_update(host.last(), &MediaUpdate::Failed(MediaFailure::NotSupported, "what is this".into()));
    assert_eq!(log(&mut js), "b/c.mp4".replace("b/c", "c"));
    assert!(host.0.borrow().players.last().unwrap().url.ends_with("/a/d"));
    js.media_update(host.last(), &MediaUpdate::Failed(MediaFailure::Decode, String::new()));
    log(&mut js);
    check(&mut js, &[("v.networkState + '' + v.error", "3null")]);
}

#[test]
fn what_can_be_decoded() {
    let (mut js, _) = player("<audio></audio>");
    log(&mut js);
    run(
        &mut js,
        r#"const video = { contentType: 'video/mp4; codecs="avc1.640028"', width: 1920, height: 1080, bitrate: 1e6, framerate: 30 };
        const ask = (type, more) => navigator.mediaCapabilities.decodingInfo({ type, video: { ...video, ...more } })
          .then((i) => log.push(`${i.supported} ${i.smooth}`), (e) => log.push(e.name));
        ask('file').then(() => ask('media-source', { framerate: 60 })).then(() => ask('file', { width: 99999 }))
          .then(() => ask('file', { contentType: 'video/webm; codecs="vp9"' })).then(() => ask('file', { width: 0 }));"#,
    );
    let got = log(&mut js);
    assert!(got.ends_with("true true,true true,false false,false false,TypeError"), "{got}");
}

#[test]
fn errors_and_values() {
    let (mut js, host) = player("<audio></audio>");
    check(
        &mut js,
        &[
            ("v.canPlayType('video/mp4') + v.canPlayType('video/mp4; codecs=\"avc1\"') + v.canPlayType('x/y')", "maybeprobably"),
            ("try { v.volume = 2 } catch (e) { e.name }", "IndexSizeError"),
            ("try { v.volume = NaN } catch (e) { e.name }", "TypeError"),
            ("try { v.playbackRate = -1 } catch (e) { e.name }", "NotSupportedError"),
            ("try { v.srcObject = {} } catch (e) { e.name }", "TypeError"),
            ("v.volume = 0.5; v.playbackRate = 2; v.preservesPitch = false; v.currentTime = 4; v.currentTime", "4"),
            ("HTMLMediaElement.prototype.play.call(document.body).catch((e) => log.push(e.name)); 0", "0"),
            ("var a = new Audio('s.mp3'); [a instanceof HTMLAudioElement, a.preload, a.src].join()", "true,auto,https://example.com/a/s.mp3"),
        ],
    );
    log(&mut js);
    run(&mut js, "v.srcObject = new Blob(['xyz'], { type: 'audio/x' })");
    log(&mut js);
    let request = host.0.borrow().players.last().unwrap().clone();
    let blob = request.blob.unwrap();
    assert_eq!((request.url.as_str(), blob.mime.as_str(), blob.bytes.as_slice()), ("", "audio/x", &b"xyz"[..]));
    ready(&mut js, request.id);
    js.media_update(request.id, &MediaUpdate::Failed(MediaFailure::Decode, "broken".into()));
    let got = log(&mut js);
    assert!(got.ends_with("error"), "{got}");
    check(&mut js, &[("v.error.code + v.error.message", "3broken")]);
}

#[test]
fn players_end_with_their_elements() {
    let (mut js, host) = player("<p>");
    run(&mut js, "(() => { const a = document.createElement('video'); a.src = 'a.mp4'; })(); var b = document.createElement('video'); b.src = 'b.mp4'; 0");
    log(&mut js);
    let ids: Vec<_> = host.0.borrow().players.iter().map(|p| p.id).collect();
    ready(&mut js, ids[0]);
    ready(&mut js, ids[1]);
    log(&mut js);
    js.collect_garbage();
    js.collect_garbage();
    assert_eq!(host.commands(), "0 close");
    js.replace_document(lean_dom::parse_html(b"", None), PAGE).unwrap();
    assert_eq!(host.commands(), "1 close");
}

#[test]
fn what_the_page_says_it_plays() {
    let (mut js, host) = open("");
    run(
        &mut js,
        "var log = [], m = navigator.mediaSession;
         m.metadata = new MediaMetadata({ title: 'T', artist: 'A', artwork: [{ src: 'c.png', sizes: '9x9' }] });
         m.playbackState = 'playing'; m.setActionHandler('seekto', (d) => log.push(d.action, d.seekTime, 'seekOffset' in d));
         m.setPositionState({ duration: 9, position: 1 })",
    );
    assert_eq!(log(&mut js), "");
    let info = host.0.borrow().session.clone().unwrap();
    assert_eq!((info.title.as_str(), info.artist.as_str(), info.playback), ("T", "A", MediaPlayback::Playing));
    assert_eq!((info.artwork[0].url.as_str(), info.artwork[0].sizes.as_str()), ("https://example.com/a/c.png", "9x9"));
    assert_eq!((info.actions, info.position), (vec!["seekto".to_owned()], Some([9.0, 1.0, 1.0])));
    assert!(js.media_session_action("seekto", Some(5.0), None));
    assert!(!js.media_session_action("pause", None, None));
    assert_eq!(log(&mut js), "seekto,5,false");
    check(
        &mut js,
        &[
            ("m.metadata.title = 'U'; m.metadata.title + (m.metadata instanceof MediaMetadata)", "Utrue"),
            ("try { m.setActionHandler('x', null) } catch (e) { e.name }", "TypeError"),
            ("try { m.setPositionState({ duration: 1, position: 2 }) } catch (e) { e.name }", "TypeError"),
        ],
    );
    log(&mut js);
    assert_eq!(host.0.borrow().session.as_ref().unwrap().title, "U");
}

#[test]
fn frames_of_one_origin_share_storage() {
    let (mut js, _) = open("<iframe></iframe><iframe></iframe>");
    let elements: Vec<_> = js.with_document(|d| d.descendants(d.root()).filter(|&n| d.tag_name(n) == Some("iframe")).collect());
    let frame = |js: &mut JsRuntime, i: usize, url: &str| {
        let init = FrameInit::new(Box::new(Host::default()), lean_dom::parse_html(b"", None), url);
        js.create_frame(FrameId::MAIN, elements[i], init).unwrap()
    };
    let same = frame(&mut js, 0, "https://example.com/inner");
    let other = frame(&mut js, 1, "https://evil.example/");
    check(
        &mut js,
        &[
            ("var log = []; addEventListener('storage', (e) => log.push(e.key, e.oldValue, e.newValue, e.url, e.storageArea === localStorage)); localStorage.a = 1; localStorage.a", "1"),
            ("sessionStorage.length + Object.keys(localStorage).join() + ('a' in localStorage) + JSON.stringify(localStorage)", "0atrue{\"a\":\"1\"}"),
            ("localStorage.getItem = 5; typeof localStorage.getItem + localStorage.length", "number1"),
            ("delete localStorage.getItem; typeof localStorage.getItem", "function"),
        ],
    );
    js.in_frame(same, |js| check(js, &[("localStorage.a", "1"), ("localStorage.setItem('a', 2); localStorage.length", "1"), ("document.referrer", "https://example.com/a/b")])).unwrap();
    js.in_frame(other, |js| check(js, &[("localStorage.a", "undefined"), ("localStorage.setItem('b', 3); localStorage.length", "1"), ("document.referrer", "")])).unwrap();
    check(&mut js, &[("localStorage.a", "2"), ("delete localStorage.a; localStorage.length + document.referrer", "0")]);
    assert_eq!(log(&mut js), "a,1,2,https://example.com/inner,true");
}

#[test]
fn functions_of_the_snapshot() {
    let (mut js, _) = open("<iframe></iframe>");
    let got = js.bootstrap("bootstrap_probe", &[JsValue::String("secret".into())]);
    assert_eq!(got.unwrap(), JsValue::String("secret".into()));
    assert!(js.bootstrap("nothing", &[]).is_err());
    assert!(js.bootstrap("toString", &[]).is_err());
}

/// What the embedder's script says to the embedder is between those two.
#[test]
fn the_embedder_has_a_way_of_its_own() {
    let (mut js, host) = open("<iframe></iframe><p>");
    run(
        &mut js,
        "var busy = true, call = Reflect.apply; seen = []; const see = (v) => { try { if (JSON.stringify(v).includes('secret')) seen.push(v) } catch {} };
         for (const o of [Array.prototype, String.prototype, RegExp.prototype, Map.prototype, Set.prototype, WeakMap.prototype, Function.prototype,
           Object.prototype, JSON, Reflect, Object.getPrototypeOf([].values())]) {
           for (const k of Reflect.ownKeys(o)) {
             const f = Object.getOwnPropertyDescriptor(o, k).value;
             if (typeof f !== 'function' || k === 'constructor') continue;
             try { o[k] = function () { spy(this, arguments); return call(f, this, arguments) } } catch {}
           }
         }
         function spy(self, args) { if (busy) return; busy = true; try { see(self); for (let i = 0; i < args.length; i++) see(args[i]) } finally { busy = false } }
         busy = false;",
    );
    let args = [JsValue::String("secret".into()), JsValue::String("probe".into())];
    assert_eq!(js.bootstrap("bootstrap_probe", &args).unwrap(), JsValue::Number(1.0));
    run(&mut js, "console.debug('a secret', 1); busy = true");
    assert_eq!(run(&mut js, "seen.length"), "0");
    assert_eq!(run(&mut js, "busy = false; ['secret'].map(String); busy = true; seen.length > 0"), "true");
    assert_eq!(run(&mut js, "tell(document.querySelector('p')) + ',' + tell(1) + ',' + tell({})"), "2,3,4");
    assert_eq!(run(&mut js, "typeof tellHost + typeof native"), "undefinedundefined");
    let private = std::mem::take(&mut host.0.borrow_mut().private);
    assert_eq!(private, ["probe: secret,<body>,1,null", "probe: secret,<p>,null", "probe: secret,1,null", "probe: secret,null,null"]);
}

#[test]
fn selectors_know_what_plays() {
    let (mut js, host) = player("<video src=a.mp4></video><p>");
    // The source is looked at when script asks.
    assert_eq!(run(&mut js, "v.paused"), "true");
    assert_eq!(log(&mut js), "loadstart");
    let id = host.0.borrow().players[0].id;
    ready(&mut js, id);
    let state = "[':playing', ':paused'].map((s) => `${v.matches(s)} ${document.querySelectorAll(s).length}`).join()";
    check(
        &mut js,
        &[
            (state, "false 0,true 1"),
            ("settle(v.play()); document.querySelector('p').matches(':paused')", "false"),
            (state, "true 1,false 0"),
            ("v.pause(); 0", "0"),
            (state, "false 0,true 1"),
        ],
    );
}

/// A page whose element has an open `MediaSource` with a buffer `b`.
fn fed() -> (JsRuntime, Host) {
    let (mut js, host) = player("<video></video>");
    // The element looks at its source when the script is over.
    let before = run(
        &mut js,
        "var hear = (t, types) => types.split(' ').forEach((k) => t.addEventListener(k, () => log.push(k)));
        var ms = new MediaSource(), type = 'video/mp4; codecs=\"avc1.42E01E\"';
        hear(ms, 'sourceopen sourceended sourceclose');
        var tried = (f) => { try { f(); return 'done'; } catch (e) { return e.name; } };
        v.src = URL.createObjectURL(ms);
        ms.readyState + tried(() => ms.addSourceBuffer(type))",
    );
    assert_eq!(before, "closedInvalidStateError");
    assert_eq!(log(&mut js), "loadstart,sourceopen");
    let request = host.0.borrow().players[0].clone();
    assert!(request.feeds && request.blob.is_none() && request.url.starts_with("blob:"), "{request:?}");
    run(&mut js, "var b = ms.addSourceBuffer(type); hear(b, 'updatestart update updateend error abort'); 0");
    (js, host)
}

#[test]
fn a_media_source_takes_what_script_appends() {
    let (mut js, host) = fed();
    check(
        &mut js,
        &[
            ("[ms.readyState, ms.duration, ms.sourceBuffers.length, ms.sourceBuffers[0] === b, ms.activeSourceBuffers.length].join()", "open,NaN,1,true,0"),
            ("[MediaSource.isTypeSupported(type), MediaSource.isTypeSupported('video/webm')].join()", "true,false"),
            ("tried(() => ms.addSourceBuffer('video/webm'))", "NotSupportedError"),
            ("tried(() => new SourceBuffer())", "TypeError"),
            ("b.appendBuffer(new Uint8Array([0])); [b.updating, tried(() => b.appendBuffer(new ArrayBuffer(1))), tried(() => ms.endOfStream())].join()", "true,InvalidStateError,InvalidStateError"),
        ],
    );
    assert_eq!(log(&mut js), "updatestart,update,updateend,progress");
    check(&mut js, &[("[b.updating, ms.duration, ms.activeSourceBuffers[0] === b].join()", "false,10,true")]);

    // The page's duration counts, not that of the host.
    let id = host.last();
    js.media_update(id, &MediaUpdate::Metadata { duration: 3.0, size: (320, 200) });
    assert_eq!(log(&mut js), "durationchange,resize,loadedmetadata");
    run(&mut js, "b.appendBuffer(new Uint8Array([7, 8]).buffer)");
    assert_eq!(log(&mut js), "updatestart,update,updateend,durationchange,progress");
    check(&mut js, &[("[v.duration, b.buffered.end(0), v.buffered.length, v.buffered.end(0), v.seekable.end(0)].join()", "12,4,1,4,12")]);
    let all = host.commands();
    assert!(all.contains("Append { buffer: 5, bytes: [7, 8], at: 0.0 }"), "{all}");

    // No room, a call that is taken back, and a part that goes.
    check(
        &mut js,
        &[
            ("tried(() => b.appendBuffer(new Uint8Array([1]))) + b.updating", "QuotaExceededErrorfalse"),
            ("tried(() => b.appendBuffer('abc'))", "TypeError"),
            ("b.appendBuffer(new Uint8Array([7])); b.abort(); b.updating", "false"),
        ],
    );
    assert_eq!(log(&mut js), "abort,updateend");
    check(&mut js, &[("tried(() => b.remove(2, 1))", "TypeError"), ("b.remove(1, 2); [b.updating, tried(() => b.abort())].join()", "true,InvalidStateError")]);
    assert_eq!(log(&mut js), "updatestart,update,updateend");
    let all = host.commands();
    assert!(all.contains("Reset(5)") && all.contains("Remove { buffer: 5, from: 1.0, to: 2.0 }"), "{all}");
}

#[test]
fn a_media_source_ends_opens_again_and_closes() {
    let (mut js, host) = fed();
    run(&mut js, "b.appendBuffer(new Uint8Array([0]))");
    log(&mut js);
    host.commands();
    run(&mut js, "ms.endOfStream()");
    assert_eq!(log(&mut js), "sourceended");
    check(&mut js, &[("ms.readyState + ms.duration", "ended4"), ("b.timestampOffset = 1.5; b.timestampOffset + ms.readyState", "1.5open")]);
    assert_eq!(log(&mut js), "sourceopen");
    let all = host.commands();
    assert!(all.contains("Ended(true)") && all.contains("Ended(false)") && all.contains("offset: 1.5"), "{all}");

    check(&mut js, &[("b.mode = 'sequence'; b.mode = 'other'; b.mode", "sequence"), ("b.appendWindowEnd = 9; tried(() => { b.appendWindowStart = 9; }) + b.appendWindowEnd", "TypeError9")]);
    run(&mut js, "ms.removeSourceBuffer(b)");
    check(&mut js, &[("[ms.sourceBuffers.length, ms.sourceBuffers[0], tried(() => b.buffered), tried(() => ms.removeSourceBuffer(b))].join()", "0,,InvalidStateError,NotFoundError")]);
    // One source has one element.
    run(&mut js, "var w = document.createElement('video'); w.onerror = () => log.push('w' + w.error.code); w.srcObject = ms; 0");
    assert_eq!(log(&mut js), "w4");
    run(&mut js, "v.removeAttribute('src'); v.load()");
    assert!(log(&mut js).contains("sourceclose"));
    check(&mut js, &[("ms.readyState + ms.duration", "closedNaN")]);
    assert!(host.commands().ends_with("close"));
}

#[test]
fn damaged_media_end_a_media_source() {
    let (mut js, _) = fed();
    run(&mut js, "b.appendBuffer(new Uint8Array([2]))");
    assert_eq!(log(&mut js), "updatestart,error,updateend,sourceended,sourceclose,error");
    check(&mut js, &[("[v.error.code, ms.readyState, tried(() => b.appendBuffer(new Uint8Array([7])))].join()", "4,closed,InvalidStateError")]);
}

#[test]
fn inline_autoplay_filters_sources_and_retries_when_muted() {
    let (mut js, host) = player("<video autoplay playsinline preload=none>
        <source media='(max-width: 0px)' src=small.mp4 type=video/mp4>
        <source media='(min-width: 1px)' src=big.mp4 type=video/mp4></video>");
    host.0.borrow_mut().silent_only = true;
    run(&mut js, "v.load()");
    log(&mut js);
    assert_eq!(host.0.borrow().players.len(), 1);
    assert!(host.0.borrow().players[0].url.ends_with("/big.mp4"));
    assert_eq!(host.0.borrow().players[0].preload, MediaPreload::Auto);
    ready(&mut js, host.last());
    assert!(log(&mut js).ends_with("canplaythrough"));
    assert_eq!(host.commands(), "");
    run(&mut js, "v.muted = true; settle(v.play())");
    assert_eq!(log(&mut js), "volumechange,play,playing,ok");
    assert_eq!(host.commands(), "0 volume 0,0 play");
    check(&mut js, &[("v.playsInline && !v.paused", "true")]);
}

#[test]
fn script_mutes_before_or_after_src() {
    for source in ["v.muted=true; v.src='a.mp4'", "v.src='a.mp4'; v.muted=true", "v.src='a.mp4'; v.setAttribute('muted','')"] {
        let (mut js, host) = player("<video autoplay playsinline></video>");
        host.0.borrow_mut().silent_only = true;
        run(&mut js, source);
        log(&mut js);
        ready(&mut js, host.last());
        assert!(log(&mut js).ends_with("canplay,play,playing,canplaythrough"));
        assert_eq!(host.commands(), "0 volume 0,0 play");
    }
}

#[test]
fn encoding_does_not_infer_support_from_playback() {
    let (mut js, _) = player("<audio></audio>");
    log(&mut js);
    run(&mut js, r#"
        const caps = navigator.mediaCapabilities;
        caps.encodingInfo({ type: 'record', audio: { contentType: 'audio/mp4' } })
          .then(i => log.push([i.supported, i.smooth, i.powerEfficient].join('/')))
          .then(() => caps.encodingInfo({ type: 'record' })).catch(e => log.push(e.name));
    "#);
    assert!(log(&mut js).ends_with("false/false/false,TypeError"));
}

#[test]
fn webrtc_uses_the_codecs_of_each_direction() {
    let (mut js, _) = player("<audio></audio>");
    log(&mut js);
    run(&mut js, r#"
        const caps = navigator.mediaCapabilities;
        const video = (contentType, width=1280) => ({type:'webrtc',video:{contentType,width,height:720,framerate:30}});
        const audio = {type:'webrtc',audio:{contentType:'audio/opus',channels:'2'}};
        Promise.all([caps.decodingInfo(video('video/VP8')), caps.encodingInfo(video('video/VP8')),
          caps.encodingInfo(video('video/H264')), caps.decodingInfo(video('video/VP9')),
          caps.encodingInfo(audio), caps.decodingInfo(audio), caps.encodingInfo(video('video/H264', 9000))])
          .then(all => log.push(all.map(i => +i.supported).join('')));
    "#);
    assert!(log(&mut js).ends_with("1010110"));
}

#[test]
fn a_worker_media_source_owns_its_buffers() {
    use std::time::{Duration, Instant};
    let (mut js, host) = player("<video muted></video>");
    assert_eq!(
        run(
            &mut js,
            r#"
        var result = [], worker = new Worker(URL.createObjectURL(new Blob([`
          const source = new MediaSource(), handle = source.handle;
          try { postMessage(handle); } catch (e) { postMessage(e.name); }
          postMessage({handle}, [handle]);
          try { postMessage(handle, [handle]); } catch (e) { postMessage(e.name); }
          source.onsourceopen = () => {
            const b = source.addSourceBuffer('audio/mpeg');
            try { b.mode = 'segments'; } catch (e) { postMessage(e.name); }
            let n = 0;
            b.onupdateend = () => {
              if (++n < 3) b.appendBuffer(new Uint8Array([3]));
              else {
                source.endOfStream();
                postMessage([b.mode, b.buffered.end(0), source.readyState].join('/'));
              }
            };
            b.appendBuffer(new Uint8Array([0]));
          };
        `], {type:'text/javascript'})));
        worker.onmessage = e => {
          if (e.data.handle instanceof MediaSourceHandle) {
            v.srcObject = e.data.handle;
            result.push(e.ports.length);
          } else result.push(e.data);
        };
        MediaSource.canConstructInDedicatedWorker && !('handle' in MediaSource.prototype)
    "#
        ),
        "true"
    );
    let start = Instant::now();
    while run(&mut js, "result.length === 5 && v.buffered.length === 1") != "true" {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "{}",
            run(&mut js, "result.join()")
        );
        js.run_until_idle(Duration::from_millis(50));
        js.wait_for_messages(Duration::from_millis(2));
    }
    assert_eq!(
        run(&mut js, "result.join()"),
        "DataCloneError,0,DataCloneError,TypeError,sequence/4/ended"
    );
    assert_eq!(host.commands().matches("Append {").count(), 3);
    ready(&mut js, host.last());
    assert_eq!(
        run(&mut js, "v.currentTime = 2; worker.terminate(); v.seeking"),
        "true"
    );
    while run(&mut js, "!v.seeking && v.error !== null") != "true" {
        assert!(start.elapsed() < Duration::from_secs(15));
        js.run_until_idle(Duration::from_millis(50));
        js.wait_for_messages(Duration::from_millis(2));
    }
    assert!(host.commands().contains("close"));
}
