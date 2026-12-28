//! Module workers and the audio graph, with the clock in place of speakers.
mod common;

use common::{page, run};
use lean_js::JsRuntime;
use std::time::{Duration, Instant};

fn open() -> JsRuntime {
    let (mut js, host) = page("<p>");
    host.0.borrow_mut().workers = true;
    run(&mut js, "var result = '', blob = source => URL.createObjectURL(new Blob([source], {type:'text/javascript'}))");
    js
}

fn until(js: &mut JsRuntime, condition: &str) {
    let start = Instant::now();
    while run(js, condition) != "true" {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "{condition}: {}",
            run(js, "result")
        );
        js.run_until_idle(Duration::from_millis(50));
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn worklet_scope_ports_and_automation() {
    let mut js = open();
    run(
        &mut js,
        r#"
        var c = new OfflineAudioContext(1, 256, 8000);
        (async () => {
          const url = blob(`
            if (typeof window !== 'undefined' || typeof document !== 'undefined' ||
                typeof fetch !== 'undefined' || sampleRate !== 8000) throw Error();
            globalThis.loaded = 1;
            registerProcessor('gain', class extends AudioWorkletProcessor {
              static get parameterDescriptors() {
                return [{name:'gain', defaultValue:1, minValue:0, maxValue:2},
                        {name:'bias', automationRate:'k-rate'}];
              }
              constructor(options) {
                super();
                this.port.onmessage = e => this.port.postMessage(options.processorOptions + e.data);
              }
              process(inputs, outputs, p) {
                const out = outputs[0][0];
                if (out.length !== 128 || p.bias.length !== 1 || currentTime !== currentFrame / sampleRate) throw Error();
                for (let i=0; i<128; ++i) out[i] = inputs[0][0][i] * (p.gain[i] ?? p.gain[0]) + p.bias[0];
                return true;
              }
            });
          `);
          await c.audioWorklet.addModule(url);
          await c.audioWorklet.addModule(url);
          await c.audioWorklet.addModule(blob(`
            if (globalThis.loaded !== 1) throw Error();
            registerProcessor('scale', class extends AudioWorkletProcessor {
              process([input], [output]) {
                for (let i=0;i<128;i++) output[0][i] = input[0][i] * 2;
                // No return value. The input keeps this transform active.
              }
            });
          `));
          const a = new AudioWorkletNode(c, 'gain', {processorOptions:40, parameterData:{bias:0.25}});
          const b = new AudioWorkletNode(c, 'scale');
          const reply = new Promise(resolve => a.port.onmessage = e => resolve(e.data));
          a.port.postMessage(2);
          const answer = await reply;
          const gain = a.parameters.get('gain');
          gain.setValueAtTime(0,0).linearRampToValueAtTime(1,128/8000);
          const s = c.createConstantSource();
          s.connect(a).connect(b).connect(c.destination);
          s.start();
          const data = (await c.startRendering()).getChannelData(0);
          result = [answer, a.port instanceof MessagePort, gain.defaultValue, a.parameters.get('bias').automationRate,
                    typeof loaded, typeof registerProcessor, data[0], data[64], data[128], data[255]].join();
        })().catch(e => result = String(e));
    "#,
    );
    until(&mut js, "result !== ''");
    assert_eq!(
        run(&mut js, "result"),
        "42,true,1,k-rate,undefined,undefined,0.5,1.5,2.5,2.5"
    );
}

#[test]
fn worklet_late_output_is_silent_and_other_nodes_keep_playing() {
    let mut js = open();
    run(
        &mut js,
        r#"
        var c = new AudioContext(), a = c.createAnalyser(), started = false;
        c.audioWorklet.addModule(blob(`
          registerProcessor('stuck', class extends AudioWorkletProcessor {
            process(inputs, outputs) {
              outputs[0][0].fill(1);
              this.port.postMessage('started');
              while (true) {}
            }
          });
        `)).then(() => {
          const node = new AudioWorkletNode(c, 'stuck', {numberOfInputs:0});
          node.port.onmessage = () => started = true;
          const source = c.createConstantSource();
          source.offset.value = 0.25;
          source.connect(a);
          source.start();
          node.connect(a).connect(c.destination);
          result = 'ready';
        }, e => result = String(e));
    "#,
    );
    until(&mut js, "result !== ''");
    assert_eq!(run(&mut js, "result"), "ready");
    js.user_activated();
    run(&mut js, "c.resume()");
    until(&mut js, "started && c.currentTime > 0.3");
    assert_eq!(run(&mut js, "var samples = new Float32Array(128); a.getFloatTimeDomainData(samples); samples.every(v => v === 0.25)"), "true");
    run(&mut js, "c.close()");
}

#[test]
fn worklet_rejects_duplicate_registration() {
    let mut js = open();
    run(
        &mut js,
        r#"
        var c = new AudioContext();
        c.audioWorklet.addModule(blob(`
          class P extends AudioWorkletProcessor { process() { return true; } }
          registerProcessor('dup', P);
          registerProcessor('dup', P);
        `)).then(() => result = 'unexpected', e => result = e.name);
    "#,
    );
    until(&mut js, "result !== ''");
    assert_eq!(run(&mut js, "result"), "AbortError");
    run(&mut js, "c.close()");
}

#[test]
fn worklet_failures_do_not_stop_another_instance() {
    let mut js = open();
    run(
        &mut js,
        r#"
        var c = new OfflineAudioContext(1, 256, 48000), errors = 0;
        (async () => {
          await c.audioWorklet.addModule(blob(`
            registerProcessor('once', class extends AudioWorkletProcessor {
              constructor(options) {
                super();
                this.value = options.processorOptions;
              }
              process(inputs, outputs) {
                if (!this.value) throw Error();
                outputs[0][0].fill(this.value);
                return false;
              }
            });
          `));
          for (const value of [0, 0.5]) {
            const n = new AudioWorkletNode(c, 'once', {numberOfInputs:0, processorOptions:value});
            n.onprocessorerror = () => ++errors;
            n.connect(c.destination);
          }
          const data = (await c.startRendering()).getChannelData(0);
          result = [errors, data[127], data[128]].join();
        })().catch(e => result = String(e));
    "#,
    );
    until(&mut js, "result !== ''");
    assert_eq!(run(&mut js, "result"), "1,0.5,0");
}

#[test]
fn worklet_live_source_reaches_the_analyser() {
    let mut js = open();
    run(
        &mut js,
        r#"
        var c = new AudioContext(), a = c.createAnalyser(), samples = new Float32Array(128);
        c.audioWorklet.addModule(blob(`
          registerProcessor('source', class extends AudioWorkletProcessor {
            process(inputs, outputs) {
              outputs[0][0].fill(0.75);
              return true;
            }
          });
        `)).then(() => {
          new AudioWorkletNode(c, 'source', {numberOfInputs:0}).connect(a).connect(c.destination);
          result = 'ready';
        }, e => result = String(e));
    "#,
    );
    until(&mut js, "result !== ''");
    assert_eq!(run(&mut js, "result"), "ready");
    js.user_activated();
    run(&mut js, "c.resume()");
    until(
        &mut js,
        "a.getFloatTimeDomainData(samples); samples.every(v => v === 0.75)",
    );
    run(&mut js, "c.close()");
}

#[test]
fn each_module_sends_its_own_credentials() {
    use lean_js::{FetchCredentials, WorkerScriptKind};
    let (mut js, host) = page("<p>");
    host.0.borrow_mut().workers = true;
    run(
        &mut js,
        r#"
        var c = new AudioContext(), result = '';
        const make = () => URL.createObjectURL(new Blob(['export {}'], {type:'text/javascript'}));
        (async () => {
          await c.audioWorklet.addModule(make(), {credentials:'include'});
          await c.audioWorklet.addModule(make(), {credentials:'omit'});
          result = 'done';
        })().catch(e => result = String(e));
    "#,
    );
    until(&mut js, "result !== ''");
    assert_eq!(run(&mut js, "result"), "done");
    let requests = host.0.borrow();
    assert_eq!(
        requests
            .scripts
            .iter()
            .map(|r| (r.kind, r.credentials))
            .collect::<Vec<_>>(),
        [
            (WorkerScriptKind::AudioWorklet, FetchCredentials::Include),
            (WorkerScriptKind::AudioWorklet, FetchCredentials::Omit),
        ]
    );
    drop(requests);
    run(&mut js, "c.close()");
}

#[test]
fn offline_timeout_rejects_and_reports_the_whole_worker() {
    let mut js = open();
    run(
        &mut js,
        r#"
        var result = '', errors = 0, nodes = [];
        (async () => {
          const c = new OfflineAudioContext(1,128,48000);
          await c.audioWorklet.addModule(blob(`
            registerProcessor('stall', class extends AudioWorkletProcessor {
              process() { while (true) {} }
            });
          `));
          for (let i=0; i<24; ++i) {
            const n = new AudioWorkletNode(c, 'stall', {numberOfInputs:0});
            nodes.push(n);
            n.onprocessorerror = () => ++errors;
            n.connect(c.destination);
          }
          await c.startRendering();
          result = 'unexpected';
        })().catch(e => result = e.name + '/' + errors);
    "#,
    );
    until(&mut js, "result !== ''");
    assert_eq!(run(&mut js, "result"), "OperationError/24");
}
