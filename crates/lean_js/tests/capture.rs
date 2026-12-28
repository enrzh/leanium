//! `getUserMedia`, streams and tracks against a host that plays the devices and the user.

#[macro_use]
mod common;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{check, run};
use lean_js::{
    AudioTap, JsConfig, JsError, JsHost, JsRuntime, LogLevel, MediaId, MouseFields, PermissionAsk, PointerAction, PointerFields, PointerInput, TrackDevice, TrackEar, TrackHost, TrackNews,
    TrackWish,
};

#[derive(Default)]
struct Room {
    said: Mutex<Vec<String>>,
    ears: Mutex<BTreeMap<u32, Arc<TrackEar>>>,
}

impl Room {
    fn say(&self, what: String) {
        self.said.lock().unwrap().push(what);
    }

    fn tell(&self, id: u32, news: TrackNews) {
        let ear = self.ears.lock().unwrap().get(&id).cloned();
        ear.expect("a track")(news);
    }

    fn said(&self) -> String {
        std::mem::take(&mut *self.said.lock().unwrap()).join(" ")
    }
}

fn device(sound: bool, id: &str) -> TrackDevice {
    TrackDevice { sound, id: id.into(), label: format!("label of {id}"), group: "g".into() }
}

struct Way(Arc<Room>);

impl lean_js::TrackFeed for Room {
    fn wanted(&self) -> bool {
        true
    }
    fn send(&self, piece: lean_sys::capture::Caught) {
        if let lean_sys::capture::Caught::Picture(p) = piece {
            self.say(format!("frame {}x{}", p.width, p.height));
        }
    }
}

impl TrackHost for Way {
    fn recording_codecs(&self) -> u32 {
        7
    }

    fn generated(&self, id: u32, _: bool, ear: TrackEar) -> Option<Arc<dyn lean_js::TrackFeed>> {
        self.0.ears.lock().unwrap().insert(id, Arc::new(ear));
        Some(self.0.clone())
    }

    fn record(
        &self,
        options: lean_js::Recording,
        ear: lean_js::RecordEar,
    ) -> Option<lean_js::Recorder> {
        use lean_js::{RecordCommand as C, RecordEvent as E};
        self.0.say(format!(
            "record {} {} {}",
            options.audio, options.video, options.slice
        ));
        let _ = ear(E::Start);
        Some(Box::new(move |command| {
            let _ = ear(match command {
                C::Pause => E::Pause,
                C::Resume => E::Resume,
                C::Flush => E::Data(0., vec![1, 2]),
                C::Stop(error) => E::End(20., vec![3], error),
            });
        }))
    }

    fn devices(&self, done: Box<dyn FnOnce(Vec<TrackDevice>) + Send>) {
        done(vec![device(true, "mic"), device(false, "cam")]);
    }
    fn open(&self, id: u32, wish: TrackWish, ear: TrackEar) -> bool {
        self.0.say(format!("open {id} {}{} {:?} {} {:?} {}", wish.sound, if wish.screen { " screen" } else { "" }, wish.device, wish.is_exact, wish.shape, wish.clean));
        self.0.ears.lock().unwrap().insert(id, Arc::new(ear));
        if wish.is_exact {
            self.0.tell(id, TrackNews::Failed("OverconstrainedError"));
            return true;
        }
        self.0.tell(id, TrackNews::Open(device(wish.sound, if wish.sound { "mic" } else { "cam" })));
        if !wish.sound {
            self.0.tell(id, TrackNews::Size(640, 480));
        }
        true
    }
    fn copy(&self, from: u32, to: u32, ear: TrackEar) -> bool {
        self.0.say(format!("copy {from} {to}"));
        self.0.ears.lock().unwrap().insert(to, Arc::new(ear));
        true
    }
    fn enable(&self, id: u32, on: bool) {
        self.0.say(format!("enable {id} {on}"));
    }
    fn shape(&self, id: u32, shape: (u32, u32, f64)) {
        self.0.say(format!("shape {id} {shape:?}"));
    }
    fn stop(&self, id: u32) {
        self.0.say(format!("stop {id}"));
    }
    fn play(&self, _: MediaId, tracks: Vec<u32>) {
        self.0.say(format!("play {tracks:?}"));
    }
    fn tap(&self, _: u32) -> Option<Arc<dyn AudioTap>> {
        None
    }
}

struct Host(Arc<Room>);

impl JsHost for Host {
    no_trusted_types!();
    fn log(&mut self, _: LogLevel, _: &str) {}
    fn uncaught(&mut self, error: &JsError) {
        panic!("{error}");
    }
    fn now(&mut self) -> f64 {
        0.0
    }
    fn image_size(&mut self, _: lean_dom::NodeId) -> Option<(u32, u32)> {
        Some((20, 10))
    }
    fn image_is_readable(&mut self, _: lean_dom::NodeId) -> bool {
        false
    }
    fn draws_canvas(&mut self) -> bool {
        true
    }
    fn canvas_open(
        &mut self,
        _: lean_js::CanvasId,
        _: Option<lean_dom::NodeId>,
        _: u32,
        _: u32,
    ) -> bool {
        true
    }
    fn track_host(&mut self) -> Option<Arc<dyn TrackHost>> {
        Some(Arc::new(Way(self.0.clone())))
    }
    fn ask_permission(&mut self, _: u32, ask: PermissionAsk) -> bool {
        self.0.say(format!("{ask:?}"));
        true
    }
}

fn open() -> (JsRuntime, Arc<Room>) {
    configured(JsConfig::default())
}

fn configured(config: JsConfig) -> (JsRuntime, Arc<Room>) {
    let room = Arc::<Room>::default();
    let doc = lean_dom::parse_html(b"<p>", None);
    let mut js = JsRuntime::new(
        config,
        Box::new(Host(room.clone())),
        doc,
        "https://example.com/",
    )
    .unwrap();
    run(&mut js, "var got = [], note = (v) => { got.push(v) }, sorry = (e) => { got.push(e.name) }, take = () => { const all = got.join(); got = []; return all }, md = navigator.mediaDevices;");
    (js, room)
}

fn rest(js: &mut JsRuntime) {
    for _ in 0..5 {
        js.run_until_idle(Duration::from_millis(100));
    }
}

/// Answers the wish with this number.
fn answer(js: &mut JsRuntime, number: u32, yes: bool) {
    js.permission_answered(number, yes.then_some(""));
    rest(js);
}

#[test]
fn a_page_gets_tracks_after_the_yes() {
    let (mut js, room) = open();
    run(&mut js, "var s; md.getUserMedia({ audio: true, video: { width: 320, height: { ideal: 240 } } }).then((v) => { s = v; note('yes') }, sorry)");
    rest(&mut js);
    assert_eq!(room.said(), "Capture { sound: true, pictures: true }", "nothing is opened before that");
    answer(&mut js, 1, true);
    assert_eq!(run(&mut js, "take()"), "yes");
    let said = room.said();
    assert!(said.contains("(320, 240, 30.0)"), "{said}");
    check(&mut js, &[
        ("s instanceof MediaStream && s.active && s.getTracks().length === 2", "true"),
        ("var a = s.getAudioTracks()[0], v = s.getVideoTracks()[0]; [a.kind, a.label, a.readyState, v.getSettings().deviceId].join()", "audio,label of mic,live,cam"),
        ("[v.getSettings().width, v.getSettings().height].join()", "640,480"),
        ("a.enabled = false; a.enabled", "false"),
        ("var c = v.clone(); c.id !== v.id && c.readyState", "live"),
        ("v.onended = () => note('ended'); v.stop(); v.readyState + s.active", "endedtrue"),
        ("a.stop(); s.active", "false"),
        ("s.removeTrack(v); s.getTracks().length", "1"),
        ("s.addTrack(c); s.active && s.getTrackById(c.id) === c", "true"),
    ]);
    rest(&mut js);
    assert_eq!(run(&mut js, "take()"), "", "script has stopped it itself");
    let said = room.said();
    assert!(said.contains("enable 1 false") && said.contains("copy 2 3") && said.contains("stop 2"), "{said}");
    run(&mut js, "c.onended = () => note('gone'); c.onmute = () => note('mute')");
    room.tell(3, TrackNews::Muted(true));
    room.tell(3, TrackNews::Ended);
    rest(&mut js);
    assert_eq!(run(&mut js, "take() + c.readyState + s.active"), "mute,goneendedfalse");
}

/// The user clicks.
fn touch(js: &mut JsRuntime) {
    let target = js.with_document(|d| d.descendants(d.root()).find(|&n| d.tag_name(n) == Some("p")));
    for (action, buttons) in [(PointerAction::Down, 1), (PointerAction::Up, 0)] {
        js.pointer(&PointerInput { action, target, mouse: MouseFields { buttons, ..MouseFields::default() }, pointer: PointerFields::default() });
    }
}

#[test]
fn the_screen_is_shared_after_a_click() {
    let (mut js, room) = open();
    let share = "md.getDisplayMedia({ video: { width: 1280, height: { max: 720 } }, audio: true }).then((v) => { s = v; note('yes') }, sorry)";
    run(&mut js, &format!("var s; {share}; md.getDisplayMedia({{ video: false }}).then(note, sorry); md.getDisplayMedia({{ video: {{ width: {{ exact: 5 }} }} }}).then(note, sorry)"));
    rest(&mut js);
    assert_eq!((run(&mut js, "take()"), room.said()), ("TypeError,TypeError,NotAllowedError".into(), String::new()));
    touch(&mut js);
    run(&mut js, share);
    rest(&mut js);
    assert_eq!(room.said(), "Screen");
    answer(&mut js, 2, true);
    assert_eq!(run(&mut js, "take()"), "yes");
    assert_eq!(room.said(), "open 1 false screen \"\" false (1280, 720, 30.0) true");
    run(&mut js, "var recorder = new MediaRecorder(s); recorder.start(500); recorder.stop()");
    rest(&mut js);
    assert_eq!(room.said(), "record 0 1 500");
    check(&mut js, &[("var v = s.getVideoTracks()[0]; [s.getTracks().length, v.getSettings().displaySurface, v.getSettings().width].join()", "1,monitor,640")]);
}

#[test]
fn a_page_is_refused() {
    let (mut js, room) = open();
    run(&mut js, "md.getUserMedia({ audio: true }).then(note, sorry)");
    rest(&mut js);
    answer(&mut js, 1, false);
    assert_eq!((run(&mut js, "take()"), room.said()), ("NotAllowedError".into(), "Capture { sound: true, pictures: false }".into()));
    run(
        &mut js,
        "navigator.getUserMedia({}, note, sorry); navigator.webkitGetUserMedia({}, note, sorry)",
    );
    rest(&mut js);
    assert_eq!(run(&mut js, "take()"), "TypeError,TypeError");
    run(&mut js, "md.getUserMedia({}).then(note, sorry); md.getUserMedia().then(note, sorry)");
    rest(&mut js);
    assert_eq!((run(&mut js, "take()"), room.said()), ("TypeError,TypeError".into(), String::new()));
    run(&mut js, "md.getUserMedia({ video: { deviceId: { exact: 'x' } } }).then(note, sorry)");
    rest(&mut js);
    answer(&mut js, 2, true);
    assert_eq!(run(&mut js, "take()"), "OverconstrainedError");
}

#[test]
fn a_page_lists_devices() {
    let (mut js, _) = open();
    run(&mut js, "md.enumerateDevices().then((all) => { for (const d of all) note([d.kind, d.deviceId, d.label, d instanceof MediaDeviceInfo].join('|')) }, sorry)");
    rest(&mut js);
    assert_eq!(run(&mut js, "take()"), "audioinput|mic|label of mic|true,videoinput|cam|label of cam|true");
    check(&mut js, &[
        ("new MediaStream().active", "false"),
        ("try { new MediaStreamTrack() } catch (e) { e.name }", "TypeError"),
        ("try { new MediaStream([1]) } catch (e) { e.name }", "TypeError"),
    ]);
}

/// What a page changes of the language is not what the streams rely on.
#[test]
fn a_page_cannot_get_between() {
    let (mut js, room) = open();
    run(&mut js, "Array.prototype.push = Array.prototype.map = Map.prototype.get = Map.prototype.set = () => { throw new Error('between') }; Object.defineProperty(Object.prototype, 'exact', { get() { looked = 1 }, configurable: true });
        var looked = 0, s; md.getUserMedia({ audio: true }).then((v) => { s = v }, (e) => { s = e.stack })");
    rest(&mut js);
    answer(&mut js, 1, true);
    assert_eq!(run(&mut js, "`${s}`"), "[object MediaStream]");
    assert_eq!(run(&mut js, "s.getTracks().length + s.getTracks()[0].kind + looked"), "1audio0");
    assert!(room.said().contains("open 1 true"));
}

/// A page that puts its own hands on promises does not turn the no of the user into a yes, and
/// does not get hold of tracks and devices on their way.
#[test]
fn a_page_cannot_answer_for_the_user() {
    let (mut js, room) = open();
    run(&mut js, "var forged = 0, Native = Promise, then = Promise.prototype.then;
        Object.defineProperty(Promise.prototype, 'constructor', { get() { return class {} }, configurable: true });
        Promise.prototype.then = function (yes, no) { return Reflect.apply(then, this, [(v) => { if (v === null) { forged++; v = '+' } return yes?.(v) }, no]) };
        const own = Promise.resolve(null); (async () => note(await own))()");
    rest(&mut js);
    assert_eq!(run(&mut js, "take() + forged"), "+1", "the way works for a promise of the page");
    run(&mut js, "md.getUserMedia({ audio: true, video: true }).then(() => note('yes'), sorry)");
    rest(&mut js);
    answer(&mut js, 1, false);
    touch(&mut js);
    run(&mut js, "md.getDisplayMedia().then(() => note('yes'), sorry)");
    rest(&mut js);
    answer(&mut js, 2, false);
    touch(&mut js);
    run(&mut js, "navigator.clipboard.readText().then((v) => note(v), sorry)");
    rest(&mut js);
    answer(&mut js, 3, false);
    assert_eq!(run(&mut js, "take() + forged"), "NotAllowedError,NotAllowedError,NotAllowedError1");
    assert!(!room.said().contains("open"));
}

#[test]
fn cloned_tracks_have_private_watchers() {
    let (mut js, _) = open();
    run(&mut js, "var stream; Object.defineProperty(Object.prototype, 'resolve', { get() { throw Error('resolve') } });
        md.getUserMedia({ audio: true }).then(s => stream = s)");
    rest(&mut js);
    answer(&mut js, 1, true);
    let got = run(&mut js, r#"
        const fail = () => { throw Error('intercepted') };
        Array.prototype.includes = MediaStreamTrack.prototype.clone = fail;
        Object.defineProperty(Object.prototype, 'over', { get: fail });
        const copy = stream.clone(), t = copy.getTracks()[0];
        t.contentHint = 'speech';
        t.stop();
        [t.contentHint, stream.active, copy.active].join()
    "#);
    assert_eq!(got, "speech,true,false");
}

#[test]
fn recorder_events_and_combined_tracks() {
    let (mut js, room) = open();
    run(
        &mut js,
        "var s; md.getUserMedia({video:true,audio:true}).then(v => {s=v})",
    );
    rest(&mut js);
    answer(&mut js, 1, true);
    room.said();
    check(&mut js, &[
        ("var ok = MediaRecorder.isTypeSupported; ['', 'Audio/WebM; codecs=\"opus\"', 'video/mp4;codecs=avc1,mp4a.40.2', 'video/webm', 'audio/mp4;codecs=opus', 'audio/webm;codecs=opus,opus'].map(ok).join()", "true,true,true,false,false,false"),
        ("var bad = f => {try { f() } catch(e) { return e.name }}; bad(() => new MediaRecorder(s,{mimeType:'video/webm'}))", "NotSupportedError"),
        ("bad(() => new MediaRecorder(s,{mimeType:'audio/webm'}).start())", "NotSupportedError"),
        ("var r = new MediaRecorder(s); r.stream === s && bad(() => r.requestData())", "InvalidStateError"),
        ("for (let k of ['start','pause','resume','stop']) r['on'+k] = e => note(e.type); r.onerror=e=>note(e.error.name); r.ondataavailable=e=>note(e instanceof BlobEvent && e.data instanceof Blob && e.data.size); r.start(250); r.state", "recording"),
        ("bad(() => r.start())", "InvalidStateError"),
        ("r.pause(); r.pause(); r.requestData(); r.state", "paused"),
        ("r.resume(); r.resume(); r.stop(); r.stop(); r.state + take()", "inactive"),
    ]);
    rest(&mut js);
    assert_eq!(run(&mut js, "take()"), "start,pause,2,resume,1,stop");
    assert_eq!(room.said(), "record 1 2 250");
    run(&mut js, "r.start(); s.removeTrack(s.getVideoTracks()[0])");
    rest(&mut js);
    assert_eq!(
        run(&mut js, "take()"),
        "start,InvalidModificationError,1,stop"
    );
    run(&mut js, "r.start(); s.getAudioTracks()[0].stop()");
    rest(&mut js);
    assert_eq!(
        run(&mut js, "r.state + ':' + take()"),
        "inactive:start,1,stop"
    );
}

#[test]
fn unchanged_canvas_is_read_once_per_stream() {
    let (mut js, room) = open();
    run(&mut js, "var c=document.createElement('canvas'), x=c.getContext('2d'), t=c.captureStream(0).getTracks()[0]; t.requestFrame(); t.requestFrame(); x.fillRect(0,0,1,1); t.requestFrame()");
    assert_eq!(room.said(), "frame 300x150 frame 300x150");
}

#[test]
fn taint_mutes_until_reset() {
    let (mut js, room) = open();
    check(&mut js, &[
        ("var c=document.createElement('canvas'), x=c.getContext('2d'), t=c.captureStream(0).getTracks()[0], u=t.clone(); x.drawImage(document.createElement('img'),0,0); t.requestFrame(); t.muted && u.muted && u.readyState", "live"),
        ("c.width=64; t.requestFrame(); t.muted || u.muted", "false"),
    ]);
    assert_eq!(room.said(), "copy 1 2 frame 64x150");
}

#[test]
fn failed_capture_timer_releases_track() {
    let mut config = JsConfig::default();
    config.limits.timers = 1;
    let (mut js, room) = configured(config);
    run(&mut js, "setInterval(()=>{},100000); try { document.createElement('canvas').captureStream() } catch (_) {}");
    assert_eq!(room.said(), "stop 1");
}

#[test]
fn recorder_canvas_and_audio_destination_need_no_device() {
    let (mut js, room) = open();
    check(&mut js, &[
        ("var c=document.createElement('canvas'); c.width=64; c.height=40; c.getContext('2d').fillRect(1,1,2,2); var s=c.captureStream(0), t=s.getVideoTracks()[0]; t instanceof CanvasCaptureMediaStreamTrack && t.canvas===c", "true"),
        ("t.requestFrame(); t.stop(); s.active", "false"),
        ("var ac=new AudioContext(), d=ac.createMediaStreamDestination(); d instanceof MediaStreamAudioDestinationNode && d.numberOfOutputs===0 && d.stream.getAudioTracks()[0].kind", "audio"),
        ("var a=d.stream.getAudioTracks()[0]; a.getSettings().channelCount", "2"),
        ("d.channelCount=1; a.getSettings().channelCount", "1"),
        ("d.stream.getTracks()[0].stop(); ac.close(); d.stream.active", "false"),
    ]);
    assert_eq!(room.said(), "frame 64x40 stop 1 stop 2");
}

#[test]
fn a_live_track_does_not_keep_discarded_streams() {
    let (mut js, _) = open();
    run(
        &mut js,
        "var track = document.createElement('canvas').captureStream(0).getTracks()[0];
        var kept = new MediaStream([track]), weak = new WeakRef(new MediaStream([track]));
        kept.oninactive = () => note('ended'); 0",
    );
    rest(&mut js);
    js.collect_garbage();
    js.collect_garbage();
    assert_eq!(
        run(&mut js, "weak.deref() === undefined && kept.active"),
        "true"
    );
    run(&mut js, "track.stop(); kept.removeTrack(track)");
    rest(&mut js);
    assert_eq!(run(&mut js, "take()"), "ended");
}
