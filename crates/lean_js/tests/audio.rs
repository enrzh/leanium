//! Web Audio: what contexts compute, without a loudspeaker.

#[macro_use]
mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{check, run};
use lean_js::{AudioClip, AudioHost, JsConfig, JsError, JsHost, JsRuntime, LogLevel};

/// Decodes every file to its bytes, at 24 kHz; an empty one is broken.
#[derive(Default)]
struct Sounds {
    opened: AtomicUsize,
}

impl AudioHost for Sounds {
    fn decode(&self, bytes: Vec<u8>) -> Option<AudioClip> {
        let samples: Vec<i16> = bytes.iter().map(|b| i16::from(*b) * 256).collect();
        (!samples.is_empty()).then_some(AudioClip { rate: 24_000.0, channels: 1, samples })
    }
    fn opened(&self, freeze: Box<dyn Fn(Option<bool>) -> bool + Send>) {
        assert!(freeze(None));
        self.opened.fetch_add(1, Ordering::SeqCst);
    }
}

struct Host(Arc<Sounds>);

impl JsHost for Host {
    no_trusted_types!();
    fn log(&mut self, _: LogLevel, _: &str) {}
    fn uncaught(&mut self, error: &JsError) {
        panic!("{error}");
    }
    fn now(&mut self) -> f64 {
        0.0
    }
    fn audio_host(&mut self) -> Option<Arc<dyn AudioHost>> {
        Some(self.0.clone())
    }
}

fn open() -> (JsRuntime, Arc<Sounds>) {
    let sounds = Arc::<Sounds>::default();
    let doc = lean_dom::parse_html(b"<p>", None);
    let mut js = JsRuntime::new(JsConfig::default(), Box::new(Host(sounds.clone())), doc, "https://example.com/").unwrap();
    run(&mut js, "var got = [], note = (v) => got.push(v), sorry = (e) => got.push(e.name);
        var close = (a, b, by = 1e-3) => Math.abs(a - b) < by;
        var render = (length, rate, make) => { const c = new OfflineAudioContext(1, length, rate); make(c); return c.startRendering().then((b) => b.getChannelData(0)); }");
    (js, sounds)
}

fn until(js: &mut JsRuntime, condition: &str) {
    let start = Instant::now();
    while run(js, condition) != "true" {
        assert!(start.elapsed() < Duration::from_secs(20), "{condition}: {}", run(js, "got.join()"));
        js.run_until_idle(Duration::from_millis(100));
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn offline_contexts_compute_what_is_connected() {
    let (mut js, _) = open();
    run(&mut js, "render(1000, 8000, (c) => {
            const s = c.createConstantSource(), g = new GainNode(c, { gain: 0 });
            g.gain.setValueAtTime(0, 0).linearRampToValueAtTime(1, 0.1);
            s.connect(g).connect(c.destination); s.start(); s.stop(0.11); s.onended = () => note('ended');
        }).then((d) => note([close(d[400], 0.5, 0.01), d[850], d[900]].join()))");
    until(&mut js, "got.length === 2");
    assert_eq!(run(&mut js, "got.sort().join('|')"), "ended|true,1,0");
    // A buffer that is played twice as fast, and heard a quarter of a second later.
    run(&mut js, "got = []; render(800, 8000, (c) => {
            const b = c.createBuffer(1, 200, 8000), s = c.createBufferSource(), d = c.createDelay();
            b.getChannelData(0).fill(0.5); s.buffer = b; s.playbackRate.value = 2; d.delayTime.value = 0.05;
            s.connect(d).connect(c.destination); s.start();
        }).then((d) => note([d[390], d[450], d[520]].join()))");
    until(&mut js, "got.length === 1");
    check(&mut js, &[("got[0]", "0,0.5,0")]);
}

#[test]
fn offline_contexts_have_memory_together_and_wait_for_each_other() {
    let (mut js, _) = open();
    // 128 MiB each: four fit.
    run(&mut js, "for (let i = 0; i < 6; i++) new OfflineAudioContext(1, 1 << 25, 48000).startRendering().then((b) => note(b.length), sorry)");
    until(&mut js, "got.length === 2");
    check(&mut js, &[("got.join()", "NotSupportedError,NotSupportedError")]);
    drop(js);
    // Many short ones come one after the other.
    let (mut js, _) = open();
    run(&mut js, "for (let i = 1; i <= 20; i++) render(i, 8000, () => {}).then((d) => note(d.length))");
    until(&mut js, "got.length === 20");
    check(&mut js, &[("got.reduce((a, b) => a + b)", "210")]);
}

#[test]
fn events_and_errors_of_an_offline_context() {
    let (mut js, sounds) = open();
    run(&mut js, "var c = new OfflineAudioContext({ length: 128, sampleRate: 44100 }); c.oncomplete = (e) => note(e.renderedBuffer.length);
        c.onstatechange = () => note(c.state); c.startRendering(); c.startRendering().catch(sorry)");
    until(&mut js, "got.length === 4");
    check(&mut js, &[("got.join()", "InvalidStateError,running,128,closed"), ("c.currentTime === 128 / 44100", "true")]);
    let fails = |source: &str| format!("(() => {{ try {{ {source}; return 'no' }} catch (e) {{ return e.name }} }})()");
    run(&mut js, "var a = new AudioContext(), b = new AudioContext()");
    assert_eq!(sounds.opened.load(Ordering::SeqCst), 2);
    check(
        &mut js,
        &[
            (&fails("a.createGain().connect(b.destination)"), "InvalidAccessError"),
            (&fails("a.createGain().connect(a.destination, 1)"), "IndexSizeError"),
            (&fails("a.createGain().connect({})"), "TypeError"),
            (&fails("a.createGain().gain.value = NaN"), "TypeError"),
            (&fails("const s = a.createOscillator(); s.start(); s.start()"), "InvalidStateError"),
            (&fails("a.createOscillator().stop()"), "InvalidStateError"),
            (&fails("a.createAnalyser().fftSize = 1000"), "IndexSizeError"),
            (&fails("a.createBuffer(1, 0, 8000)"), "NotSupportedError"),
            (&fails("new AudioNode()"), "TypeError"),
            ("a.createGain().connect(a.destination) === a.destination", "true"),
            ("a.createBiquadFilter().frequency.value", "350"),
            ("a.createGain().gain.minValue < -3e38", "true"),
            ("a.createDelay(2).delayTime.maxValue", "2"),
            ("a instanceof BaseAudioContext && webkitAudioContext === AudioContext", "true"),
            ("Object.prototype.toString.call(a.listener)", "[object AudioListener]"),
        ],
    );
    // Nothing but eight at once.
    assert_eq!(run(&mut js, "for (let i = 0; i < 6; i++) new AudioContext(); try { new AudioContext() } catch (e) { e.name }"), "NotSupportedError");
}

#[test]
fn a_context_waits_for_the_user() {
    let (mut js, _) = open();
    run(&mut js, "var c = new AudioContext({ sampleRate: 8000 }), s = c.createOscillator(), a = c.createAnalyser(); c.onstatechange = () => note(c.state);
        s.connect(a).connect(c.destination); s.start(); s.onended = () => note('ended'); c.resume().then(() => note('resumed'))");
    js.run_until_idle(Duration::from_millis(100));
    std::thread::sleep(Duration::from_millis(50));
    check(&mut js, &[("got.join() + c.state + c.currentTime", "suspended0")]);
    js.user_activated();
    run(&mut js, "c.resume()");
    until(&mut js, "got.length === 2 && c.currentTime > 0.3");
    check(&mut js, &[("got.slice().sort().join()", "resumed,running")]);
    // A tone of 440 Hz. As bytes, all that is louder than -30 dB is the same. (`top` is the window.)
    run(&mut js, "var f = new Float32Array(a.frequencyBinCount); a.getFloatFrequencyData(f); var loud = f.indexOf(Math.max(...f));
        var b = new Uint8Array(f.length); a.getByteFrequencyData(b); s.stop()");
    check(&mut js, &[("[b[loud], b[loud - 1], b[f.length - 1] < 100].join()", "255,255,true")]);
    check(&mut js, &[("close(loud * 8000 / 2048, 440, 5)", "true")]);
    until(&mut js, "got.length === 3");
    run(&mut js, "c.suspend().then(() => note(c.state))");
    until(&mut js, "got.length === 5");
    let at = run(&mut js, "c.currentTime");
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(run(&mut js, "c.currentTime"), at);
    run(&mut js, "c.close().then(() => note(c.state)); c.resume().catch(sorry)");
    until(&mut js, "got.length === 8");
    check(&mut js, &[("got.slice(2).sort().join()", "InvalidStateError,closed,closed,ended,suspended,suspended")]);
}

/// More changes than a parameter plans.
#[test]
fn what_is_changed_before_a_context_runs_is_not_kept() {
    let (mut js, _) = open();
    run(&mut js, "var c = new AudioContext({ sampleRate: 8000 }), s = c.createConstantSource(), g = c.createGain(), a = c.createAnalyser(), o = c.createOscillator();
        s.connect(g).connect(a).connect(c.destination); s.start();
        for (let i = 0; i < 150000; i++) g.gain.value = i;
        for (let i = 0; i < 1000; i++) { c.suspend(); g.gain.setTargetAtTime(i, 0, 1); }
        const wave = c.createPeriodicWave([0, 1], [0, 0]); for (let i = 0; i < 1000; i++) o.setPeriodicWave(wave);
        g.gain.setValueAtTime(0.25, 0)");
    js.user_activated();
    run(&mut js, "c.resume()");
    until(&mut js, "c.currentTime > 0.3");
    run(&mut js, "var d = new Float32Array(32); a.getFloatTimeDomainData(d)");
    check(&mut js, &[("d[31]", "0.25"), ("o.type", "custom")]);
}

#[test]
fn files_are_decoded_for_the_rate_of_the_context() {
    let (mut js, _) = open();
    run(&mut js, "var c = new OfflineAudioContext(1, 480, 48000), file = new Uint8Array(1000).fill(64).buffer;
        c.decodeAudioData(file, (b) => note('called')).then((b) => { note([b.length, b.sampleRate, b.numberOfChannels, file.byteLength].join());
            const s = new AudioBufferSourceNode(c, { buffer: b }); s.connect(c.destination); s.start();
            return c.startRendering().then((r) => note(close(r.getChannelData(0)[300], 0.5, 0.01) && close(b.getChannelData(0)[300], 0.5, 0.01))); });
        c.decodeAudioData(new ArrayBuffer(0)).catch(sorry); c.decodeAudioData(file).catch(sorry); c.decodeAudioData({}).catch(sorry)");
    until(&mut js, "got.length === 6");
    check(&mut js, &[("got.map(String).sort().join('|')", "2000,48000,1,0|DataCloneError|EncodingError|TypeError|called|true")]);
}

#[test]
fn a_lowpass_passes_dc() {
    let (mut js, _) = open();
    run(
        &mut js,
        "var c = new OfflineAudioContext(1, 128, 8000), filter = c.createBiquadFilter();
        var mag = new Float32Array(2), phase = new Float32Array(2);
        filter.getFrequencyResponse(new Float32Array([0, 3900]), mag, phase)",
    );
    assert_eq!(
        run(
            &mut js,
            "close(mag[0], 1) && close(phase[0], 0) && mag[1] < 0.01"
        ),
        "true"
    );
}

#[test]
fn closing_settles_pending_controls() {
    let (mut js, _) = open();
    run(
        &mut js,
        "var c = new AudioContext();
        c.resume().then(() => note('running'), sorry);
        c.suspend().then(() => note('paused'), sorry);
        c.close().then(() => note('closed'), sorry)",
    );
    until(&mut js, "got.length === 3");
    assert_eq!(
        run(&mut js, "got.sort().join()"),
        "InvalidStateError,closed,paused"
    );
}

#[test]
fn unused_offline_contexts_release_their_places() {
    let (mut js, _) = open();
    run(
        &mut js,
        "var kept = new OfflineAudioContext(1, 128, 8000);
        for (let i = 0; i < 31; i++) new OfflineAudioContext(1, 128, 8000); 0",
    );
    js.collect_garbage();
    js.collect_garbage();
    assert_eq!(
        run(&mut js, "new OfflineAudioContext(1, 128, 8000).length"),
        "128"
    );
    run(
        &mut js,
        "kept.startRendering().then(b => note(b.length), sorry)",
    );
    until(&mut js, "got.length === 1");
    assert_eq!(run(&mut js, "got.join()"), "128");
}
