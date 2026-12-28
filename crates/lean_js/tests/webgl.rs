//! WebGL as script sees it, with a host that notes the calls and answers a few of them.
#[macro_use]
mod common;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use common::{check, run};
use lean_dom::NodeId;
use lean_js::{CanvasId, GlAnswer, GlAttributes, GlData, JsConfig, JsError, JsHost, JsRuntime, LogLevel};

#[derive(Default)]
struct Notes {
    opened: Vec<(u32, u32, u32, GlAttributes)>,
    calls: Vec<(u32, Vec<f64>, GlData)>,
    shown: usize,
    pending: bool,
    lost: bool,
    blocked: bool,
    slow: bool,
    limited: bool,
    retained: Vec<f64>,
    error: u32,
}

#[derive(Clone, Default)]
struct Host(Rc<RefCell<Notes>>);

/// The number of a call in the list of the prelude.
fn number(name: &str) -> u32 {
    let text = include_str!("../src/prelude_webgl.js");
    let start = text.find("('fail getError").unwrap() + 2;
    let list = &text[start..start + text[start..].find("').split").unwrap()];
    let list = list.replace("'\n      + '", "");
    list.split(' ').position(|n| n == name).unwrap() as u32
}

impl JsHost for Host {
    no_trusted_types!();
    fn log(&mut self, _: LogLevel, _: &str) {}
    fn uncaught(&mut self, error: &JsError) {
        panic!("{}", error.message);
    }
    fn draws_canvas(&mut self) -> bool {
        true
    }
    // Loaded, with the default image_is_readable (false).
    fn image_size(&mut self, _: NodeId) -> Option<(u32, u32)> {
        Some((2, 2))
    }
    fn canvas_open(&mut self, _: CanvasId, _: Option<NodeId>, _: u32, _: u32) -> bool {
        true
    }
    fn draws_webgl(&mut self) -> bool {
        true
    }
    fn webgl_open(&mut self, id: CanvasId, width: u32, height: u32, a: GlAttributes) -> Option<[u32; 2]> {
        let mut n = self.0.borrow_mut();
        if n.blocked || n.slow && a.fail_if_major_performance_caveat {
            return None;
        }
        n.lost = false;
        n.opened.push((id.0, width, height, a));
        Some([width, height])
    }
    fn webgl(&mut self, _: CanvasId, call: u32, numbers: &[f64], data: GlData) -> GlAnswer {
        self.0.borrow_mut().calls.push((call, numbers.to_vec(), data));
        if call == number("isContextLost") {
            return GlAnswer::Bool(self.0.borrow().lost);
        }
        if call == number("retained") {
            return GlAnswer::Numbers(self.0.borrow().retained.clone());
        }
        if call == number("clientWaitSync") && numbers[2] == 0.0 {
            return GlAnswer::Number(0x911a as f64);
        }
        if call == number("getSyncParameter") {
            return GlAnswer::Number(0x9119 as f64);
        }
        if call == number("resize") {
            self.0.borrow_mut().error = 0x505;
        }
        if call == number("lose") {
            self.0.borrow_mut().error = 0x9242;
        }
        if call == number("getError") {
            return GlAnswer::Number(std::mem::take(&mut self.0.borrow_mut().error).into());
        }
        if call == number("contextInfo") {
            return GlAnswer::Numbers(vec![if self.0.borrow().limited { 0.0 } else { 1.0 }; 3]);
        }
        if call == number("getUniformLocation") {
            return GlAnswer::Numbers(vec![1.0, 4.0]);
        }
        if call == number("getActiveUniform") {
            return GlAnswer::Info("m[0]".into(), 2, 0x8b5c);
        }
        if call == number("getParameter") {
            return GlAnswer::Numbers(vec![1.0, 2.0, 3.0, 4.0]);
        }
        GlAnswer::None
    }
    fn webgl_show(&mut self, _: CanvasId) -> bool {
        let n = &mut *self.0.borrow_mut();
        n.shown += 1;
        !n.lost && !n.pending
    }
}

fn start() -> (JsRuntime, Host) {
    let host = Host::default();
    let doc = lean_dom::parse_html(b"<canvas id=c width=8 height=4></canvas>", None);
    let mut js = JsRuntime::new(JsConfig::default(), Box::new(host.clone()), doc, "https://a.b/").unwrap();
    run(&mut js, "var c = document.getElementById('c'); 0");
    (js, host)
}

#[test]
fn a_canvas_has_one_kind_of_context() {
    let (mut js, host) = start();
    check(&mut js, &[("typeof WebGLRenderingContext + WebGLRenderingContext.TEXTURE31.toString(16)", "function84df")]);
    assert!(host.0.borrow().opened.is_empty());
    check(
        &mut js,
        &[
            ("var g = c.getContext('webgl', { alpha: false }); g instanceof WebGLRenderingContext", "true"),
            ("c.getContext('experimental-webgl') === g && g.canvas === c", "true"),
            ("[c.getContext('2d'), c.getContext('webgl2')].join()", ","),
            ("var two = document.createElement('canvas'); var h = two.getContext('webgl2'); [h instanceof WebGL2RenderingContext, h === two.getContext('webgl2'), two.getContext('webgl')].join()", "true,true,"),
            ("var d = document.createElement('canvas'); d.getContext('2d'); d.getContext('webgl')", "null"),
            ("var f = new OffscreenCanvas(2, 3), o = f.getContext('webgl2'); [o instanceof WebGL2RenderingContext, o.canvas === f, o.drawingBufferHeight, f.getContext('2d')].join()", "true,true,3,"),
            ("var s = document.createElement('canvas'), r = s.getContext('bitmaprenderer'); [r instanceof ImageBitmapRenderingContext, r === s.getContext('bitmaprenderer'), s.getContext('2d'), s.getContext('webgl'), f.getContext('bitmaprenderer')].join()", "true,true,,,"),
            ("try { r.transferFromImageBitmap({}) } catch (e) { e.name }", "TypeError"),
            ("var a = g.getContextAttributes(); [a.alpha, a.depth, a.stencil, a.antialias].join()", "false,true,false,true"),
            ("[g.drawingBufferWidth, g.drawingBufferHeight, String(g)].join()", "8,4,[object WebGLRenderingContext]"),
            ("try { new WebGLRenderingContext() } catch (e) { e.name }", "TypeError"),
        ],
    );
    let (_, w, h, a) = host.0.borrow().opened[0];
    assert_eq!((w, h, a.alpha, a.depth, a.premultiplied, a.preserve, a.smooth, a.is_two), (8, 4, false, true, true, false, true, false));
    assert!(host.0.borrow().opened[1].3.is_two);
}

#[test]
fn calls_reach_the_host() {
    let (mut js, host) = start();
    run(&mut js, "var g = c.getContext('webgl'); 0");
    host.0.borrow_mut().calls.clear();
    let take = |js: &mut JsRuntime, source: &str| {
        run(js, &format!("{source}; 0"));
        std::mem::take(&mut host.0.borrow_mut().calls)
    };
    let calls = take(&mut js, "var b = g.createBuffer(); g.bindBuffer(g.ARRAY_BUFFER, b); g.bufferData(g.ARRAY_BUFFER, new Uint8Array([1, 2]), g.STATIC_DRAW)");
    let id = calls[0].1[1];
    assert_eq!(calls[1], (number("bindBuffer"), vec![34962.0, id], GlData::None));
    assert_eq!(calls[2], (number("bufferData"), vec![34962.0, 35044.0, 0.0], GlData::Bytes(vec![1, 2])));
    let calls = take(&mut js, "g.deleteBuffer(b); g.deleteBuffer(b); g.bindBuffer(g.ARRAY_BUFFER, b); g.bindBuffer(g.ARRAY_BUFFER, null)");
    assert_eq!(calls.iter().map(|c| c.0).collect::<Vec<_>>(), [number("remove"), number("fail"), number("bindBuffer")]);
    assert_eq!(calls[1].1, [1282.0]);
    let calls = take(&mut js, "var p = g.createProgram(), l = g.getUniformLocation(p, 'm'); g.uniform2f(l, 1, .5); g.uniform1f(null, 1); g.uniform3fv(l, [1, 2, 3])");
    assert_eq!(calls[1].2, GlData::Text("m".into()));
    assert_eq!(calls[2], (number("uniform"), vec![1.0, 4.0, 0.0, 1.0, 2.0, 1.0, 0.5], GlData::None));
    assert!(matches!(&calls[3].2, GlData::Bytes(b) if b.len() == 12));
    assert_eq!(calls.len(), 4);
    let before = host.0.borrow().shown;
    let calls = take(&mut js, "g.drawArrays(4, 0, 3); g.drawArrays(4, 0, 3); g.drawElements(4, 3, g.UNSIGNED_INT, 0)");
    assert_eq!(calls.iter().map(|c| c.0).collect::<Vec<_>>(), [number("drawArrays"), number("drawArrays"), number("fail")]);
    assert_eq!(host.0.borrow().shown, before + 1, "once at the end of the task");
    check(
        &mut js,
        &[
            ("var i = g.getActiveUniform(p, 0); [i.name, i.size, i.type].join()", "m[0],2,35676"),
            ("var v = g.getParameter(g.VIEWPORT); v instanceof Int32Array && v.join()", "1,2,3,4"),
            ("try { g.bindBuffer(g.ARRAY_BUFFER, {}) } catch (e) { e.name }", "TypeError"),
            ("g.getExtension('oes_ELEMENT_index_uint') !== null && g.getExtension('nonsense')", "null"),
        ],
    );
}

/// The older version has the calls of the newer one in its extensions, and both hand on the same.
#[test]
fn the_newer_version_has_more_calls() {
    let (mut js, host) = start();
    run(&mut js, "var g = c.getContext('webgl2'); var o = document.createElement('canvas').getContext('webgl'); 0");
    let take = |js: &mut JsRuntime, source: &str| {
        host.0.borrow_mut().calls.clear();
        run(js, &format!("{source}; 0"));
        std::mem::take(&mut host.0.borrow_mut().calls)
    };
    let calls = take(&mut js, "g.drawArraysInstanced(4, 0, 3, 5); g.drawRangeElements(4, 9, 8, 3, g.UNSIGNED_INT, 0); g.drawElements(4, 3, g.UNSIGNED_INT, 0)");
    assert_eq!(calls[0], (number("drawArrays"), vec![4.0, 0.0, 3.0, 5.0], GlData::None));
    assert_eq!((calls[1].0, calls[2].0), (number("fail"), number("drawElements")));
    let calls = take(&mut js, "var x = o.getExtension('ANGLE_instanced_arrays'), y = o.getExtension('OES_vertex_array_object'); x.drawArraysInstancedANGLE(4, 0, 3, 5); y.bindVertexArrayOES(y.createVertexArrayOES())");
    assert_eq!(calls.iter().map(|c| c.0).collect::<Vec<_>>(), ["extend", "extend", "drawArrays", "create", "bindVertexArray"].map(number));
    assert_eq!((calls[0].1[0], calls[1].1[0], calls[2].1.len()), (3.0, 2.0, 4));
    // Parts of arrays, and matrices the other way.
    let calls = take(&mut js, "var p = g.createProgram(), l = g.getUniformLocation(p, 'm'); g.uniform2uiv(l, new Uint32Array([1, 2, 3, 4]), 1, 2); g.uniformMatrix2x3fv(l, true, [1, 2, 3, 4, 5, 6]); g.uniform1fv(l, [1], 2)");
    let bytes = |v: &[u32]| GlData::Bytes(v.iter().flat_map(|v| v.to_le_bytes()).collect());
    assert_eq!(calls[2], (number("uniform"), vec![1.0, 4.0, 2.0, 1.0, 2.0], bytes(&[2, 3])));
    assert_eq!(calls[3], (number("uniform"), vec![1.0, 4.0, 0.0, 2.0, 3.0], bytes(&[1.0f32, 3.0, 5.0, 2.0, 4.0, 6.0].map(f32::to_bits))));
    assert_eq!(calls[4].0, number("fail"));
    // Pixels from an array, from a buffer, and a part of a picture.
    let calls = take(
        &mut js,
        "g.texImage3D(g.TEXTURE_3D, 0, g.R8, 1, 1, 2, 0, g.RED, g.UNSIGNED_BYTE, new Uint8Array([1, 2, 3]), 1);
         g.texSubImage3D(g.TEXTURE_3D, 0, 0, 0, 0, 1, 1, 2, g.RED, g.UNSIGNED_BYTE, 8);
         var i = new ImageData(2, 2); i.data.set([1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4]); g.pixelStorei(g.UNPACK_SKIP_PIXELS, 1);
         g.texImage2D(g.TEXTURE_2D, 0, g.RGBA, 1, 2, 0, g.RGBA, g.UNSIGNED_BYTE, i); g.texImage2D(g.TEXTURE_2D, 0, g.RGBA, 2, 2, 0, g.RGBA, g.UNSIGNED_BYTE, i);
         g.texImage2D(g.TEXTURE_2D, 0, g.R16F, 1, 1, 0, g.RED, g.HALF_FLOAT, new Uint8Array(2))",
    );
    assert_eq!(calls[0], (number("texImage3D"), vec![32879.0, 0.0, 33321.0, 1.0, 1.0, 2.0, 0.0, 6403.0, 5121.0, 0.0], GlData::Bytes(vec![2, 3])));
    assert_eq!(calls[1].1[8..], [6403.0, 5121.0, 2.0, 8.0]);
    assert_eq!(calls[3], (number("texImage2D"), vec![3553.0, 0.0, 6408.0, 1.0, 2.0, 0.0, 6408.0, 5121.0, 1.0], GlData::Bytes(vec![2, 2, 2, 2, 4, 4, 4, 4])));
    assert_eq!((calls[4].0, calls[5].0), (number("fail"), number("fail")));
    let calls = take(&mut js, "var f = g.fenceSync(g.SYNC_GPU_COMMANDS_COMPLETE, 0); g.clientWaitSync(f, 0, 0); g.transformFeedbackVaryings(p, ['a', 'b'], g.SEPARATE_ATTRIBS); g.drawBuffers([g.BACK]); g.bindBufferBase(g.UNIFORM_BUFFER, 1, null)");
    assert_eq!(calls[0].1[0], 9.0);
    assert_eq!(calls[2].2, GlData::Text("a\nb".into()));
    assert_eq!(calls[4], (number("bindBufferRange"), vec![35345.0, 1.0, 0.0], GlData::None));
    check(
        &mut js,
        &[
            ("g.getSupportedExtensions().includes('EXT_color_buffer_float') && !g.getSupportedExtensions().includes('OES_vertex_array_object')", "true"),
            ("g.getExtension('WEBGL_compressed_texture_s3tc').COMPRESSED_RGBA_S3TC_DXT5_EXT + ',' + g.getParameter(g.COMPRESSED_TEXTURE_FORMATS).length", "33779,4"),
            ("g.getExtension('WEBGL_compressed_texture_astc').COMPRESSED_SRGB8_ALPHA8_ASTC_12x12_KHR", "37853"),
            ("g.getParameter(g.VERSION) + ',' + o.getParameter(o.VERSION)", "WebGL 2.0,WebGL 1.0"),
            ("typeof o.texStorage2D + typeof o.TEXTURE_3D + g.INVALID_INDEX + WebGL2RenderingContext.RGBA8", "undefinedundefined429496729532856"),
        ],
    );
}

#[test]
fn a_pending_frame_retries_once_without_another_draw() {
    for still_full in [false, true] {
        let (mut js, host) = start();
        host.0.borrow_mut().pending = true;
        run(&mut js, "var g = c.getContext('webgl'); g.clear(g.COLOR_BUFFER_BIT); 0");
        assert_eq!(host.0.borrow().shown, 1);
        host.0.borrow_mut().pending = still_full;
        js.run_until_idle(Duration::from_secs(1));
        assert_eq!(host.0.borrow().shown, 2);
        assert_eq!(run(&mut js, "g.isContextLost()"), "false");
    }
}

#[test]
fn a_context_can_be_lost_and_come_back() {
    for (canvas, kind) in [("c", "webgl"), ("c", "webgl2"), ("new OffscreenCanvas(8, 4)", "webgl2")] {
        lost_and_back(canvas, kind);
    }
}

fn lost_and_back(canvas: &str, kind: &str) {
    let (mut js, host) = start();
    run(&mut js, &format!("var c = {canvas}, kind = '{kind}'; 0"));
    run(
        &mut js,
        "var g = c.getContext(kind), b = g.createBuffer(), seen = [];
         c.addEventListener('webglcontextlost', (e) => { seen.push(e.type, e instanceof WebGLContextEvent); e.preventDefault(); });
         c.addEventListener('webglcontextrestored', (e) => seen.push(e.type, g.isContextLost()));
         var x = g.getExtension('WEBGL_lose_context'); x.loseContext(); 0",
    );
    js.run_until_idle(Duration::from_secs(1));
    check(&mut js, &[("seen.join()", "webglcontextlost,true"), ("g.isContextLost() + ',' + g.getParameter(1)", "true,null")]);
    run(&mut js, "seen = []; x.restoreContext(); 0");
    js.run_until_idle(Duration::from_secs(1));
    check(&mut js, &[("seen.join()", "webglcontextrestored,false"), ("g.isBuffer(b) + ',' + (g.getExtension('WEBGL_lose_context') === x)", "false,false")]);
    // The host loses it.
    host.0.borrow_mut().lost = true;
    run(&mut js, "seen = []; g.clear(g.COLOR_BUFFER_BIT); 0");
    js.run_until_idle(Duration::from_secs(1));
    check(&mut js, &[("seen.join()", "webglcontextlost,true,webglcontextrestored,false")]);
    let n = host.0.borrow();
    assert_eq!(n.opened.len(), 3);
    assert!(n.opened.iter().all(|o| o == &n.opened[0]));
}

#[test]
fn manual_restore_requires_a_completed_canceled_simulated_loss() {
    let (mut js, host) = start();
    run(&mut js, "var g = c.getContext('webgl'), x = g.getExtension('WEBGL_lose_context');
        c.addEventListener('webglcontextlost', e => { e.preventDefault(); x.restoreContext(); });
        x.loseContext(); x.restoreContext(); 0");
    js.run_until_idle(Duration::from_secs(1));
    assert_eq!(run(&mut js, "g.isContextLost()"), "true");
    assert_eq!(host.0.borrow().calls.iter().filter(|c| c.0 == number("fail") && c.1 == [1282.0]).count(), 2);
    run(&mut js, "x.restoreContext(); 0");
    js.run_until_idle(Duration::from_secs(1));
    assert_eq!(run(&mut js, "g.isContextLost()"), "false");
}

#[test]
fn loss_without_drawing_invalidates_objects_and_locations() {
    let (mut js, host) = start();
    run(&mut js, "var g = c.getContext('webgl'), x = g.getExtension('WEBGL_lose_context'), seen = [];
        var old = g.createBuffer(), loc = g.getUniformLocation(g.createProgram(), 'm');
        g.getExtension('WEBGL_debug_renderer_info');
        c.addEventListener('webglcontextlost', e => {
            seen.push(e.cancelable, g.isContextLost(), g.getContextAttributes() === null);
            e.preventDefault(); x.restoreContext();
        });
        c.addEventListener('webglcontextrestored', () => seen.push(g === c.getContext('webgl'))); 0");
    host.0.borrow_mut().lost = true;
    check(&mut js, &[("g.isContextLost() && g.isContextLost()", "true")]);
    js.run_until_idle(Duration::from_secs(1));
    check(&mut js, &[("seen.join()", "true,true,true,true"), ("g.getParameter(0x9245)", "null")]);
    assert_eq!(host.0.borrow().opened.len(), 2);
    host.0.borrow_mut().calls.clear();
    run(&mut js, "g.bindBuffer(g.ARRAY_BUFFER, old); g.uniform1f(loc, 1); g.bindBuffer(g.ARRAY_BUFFER, g.createBuffer()); 0");
    let notes = host.0.borrow();
    assert_eq!(notes.calls.iter().map(|c| c.0).collect::<Vec<_>>(), ["fail", "fail", "create", "bindBuffer"].map(number));
    assert_eq!(notes.calls[0].1, [1282.0]);
    assert_eq!(notes.calls[1].1, [1282.0]);
}

#[test]
fn uncanceled_loss_or_refused_reopen_stays_lost() {
    for blocked in [false, true] {
        let (mut js, host) = start();
        run(&mut js, "var g = c.getContext('webgl2'), x = g.getExtension('WEBGL_lose_context'), seen = [];
            c.addEventListener('webglcontextlost', e => seen.push(e.type));
            c.addEventListener('webglcontextrestored', e => seen.push(e.type)); 0");
        if blocked {
            run(&mut js, "c.addEventListener('webglcontextlost', e => e.preventDefault()); 0");
        }
        host.0.borrow_mut().blocked = blocked;
        host.0.borrow_mut().lost = true;
        run(&mut js, "g.clear(g.COLOR_BUFFER_BIT); 0");
        js.run_until_idle(Duration::from_secs(1));
        host.0.borrow_mut().blocked = false;
        host.0.borrow_mut().calls.clear();
        run(&mut js, "x.restoreContext(); 0");
        assert!(host.0.borrow().calls.iter().any(|c| c.0 == number("fail") && c.1 == [1282.0]));
        js.run_until_idle(Duration::from_secs(1));
        check(&mut js, &[("[seen, g.isContextLost(), g.getSupportedExtensions()].join()", "webglcontextlost,true,")]);
        assert_eq!(host.0.borrow().opened.len(), 1);
    }
}

#[test]
fn attributes_and_extensions_follow_the_device() {
    let (mut js, host) = start();
    host.0.borrow_mut().slow = true;
    check(&mut js, &[("c.getContext('webgl', {failIfMajorPerformanceCaveat:true})", "null")]);
    host.0.borrow_mut().slow = false;
    host.0.borrow_mut().limited = true;
    check(&mut js, &[
        ("var g = c.getContext('webgl', {failIfMajorPerformanceCaveat:true}), a = g.getContextAttributes(); [a.antialias, a.failIfMajorPerformanceCaveat].join()", "false,true"),
        ("var names = g.getSupportedExtensions(); names.includes('WEBGL_debug_renderer_info') && names.every(k => g.getExtension(k) !== null)", "true"),
        ("['OES_texture_float_linear','WEBGL_compressed_texture_s3tc','EXT_texture_compression_bptc','EXT_color_buffer_float'].every(k => !names.includes(k) && g.getExtension(k) === null)", "true"),
        ("g.getExtension('webgl_DEBUG_renderer_info') === g.getExtension('WEBGL_debug_renderer_info')", "true"),
    ]);
}

#[test]
fn finish_cannot_signal_a_fence_in_the_creating_task() {
    let (mut js, _) = start();
    assert_eq!(run(&mut js, "var g = c.getContext('webgl2'), f = g.fenceSync(g.SYNC_GPU_COMMANDS_COMPLETE, 0);
        var micro; queueMicrotask(() => { micro = g.getSyncParameter(f, g.SYNC_STATUS); });
        g.finish(); g.clientWaitSync(f, 0, 0) === g.TIMEOUT_EXPIRED &&
        g.getSyncParameter(f, g.SYNC_STATUS) === g.UNSIGNALED"), "true");
    assert_eq!(run(&mut js, "micro === g.UNSIGNALED && g.clientWaitSync(f, 0, 0) === g.ALREADY_SIGNALED &&
        g.getSyncParameter(f, g.SYNC_STATUS) === g.SIGNALED"), "true");
}

#[test]
fn sync_timeouts_are_not_truncated_to_32_bits() {
    let (mut js, host) = start();
    run(&mut js, "var g = c.getContext('webgl2'), f = g.fenceSync(g.SYNC_GPU_COMMANDS_COMPLETE, 0); 0");
    host.0.borrow_mut().calls.clear();
    check(&mut js, &[
        ("g.clientWaitSync(f, 0, 2 ** 32) === g.WAIT_FAILED", "true"),
        ("g.waitSync(f, 0, g.TIMEOUT_IGNORED); g.TIMEOUT_IGNORED", "-1"),
        ("g.waitSync(f, 0, 0); g.waitSync(f, 1, -1); 0", "0"),
        ("try { g.clientWaitSync(f, 0) } catch (e) { e.name }", "TypeError"),
    ]);
    let n = host.0.borrow();
    assert_eq!(n.calls.len(), 3);
    assert_eq!(n.calls[0].1[2], 4294967296.0);
    assert!(n.calls[1..].iter().all(|c| c.0 == number("fail") && c.1 == [1281.0]));
}

#[test]
fn opaque_pixels_never_reach_the_gl_host() {
    let (mut js, host) = start();
    let result = run(
        &mut js,
        "var g = c.getContext('webgl2'), i = new Image(), flat = new OffscreenCanvas(2, 2);
         flat.getContext('2d').drawImage(i, 0, 0);
         var bitmap = flat.transferToImageBitmap();
         var probe = f => { try { f(); return 'sent'; } catch (e) { return e.name; } };
         var t = g.TEXTURE_3D, r = g.RGBA, u = g.UNSIGNED_BYTE;
         [probe(() => g.texImage2D(g.TEXTURE_2D, 0, r, r, u, i)),
          probe(() => g.texSubImage2D(g.TEXTURE_2D, 0, 0, 0, 1, 1, r, u, bitmap)),
          probe(() => g.texImage3D(t, 0, r, 1, 1, 1, 0, r, u, bitmap)),
          probe(() => g.texSubImage3D(t, 0, 0, 0, 0, 1, 1, 1, r, u, i))].join()",
    );
    assert_eq!(result, ["SecurityError"; 4].join(","));
    assert!(host.0.borrow().calls.is_empty());
}

#[test]
fn queued_creations_are_bounded_before_the_host_answers() {
    let (mut js, host) = start();
    check(
        &mut js,
        &[
            ("var g = c.getContext('webgl'), p = g.createProgram(); for (let i = 1; i < 1024; i++) g.createProgram(); g.createProgram()", "null"),
            ("g.deleteProgram(p); g.deleteProgram(p); g.createProgram() instanceof WebGLProgram", "true"),
            ("g.createProgram()", "null"),
        ],
    );
    let notes = host.0.borrow();
    let (create, fail) = (number("create"), number("fail"));
    assert_eq!(notes.calls.iter().filter(|c| c.0 == create).count(), 1025);
    assert_eq!(notes.calls.iter().filter(|c| c.0 == fail && c.1 == [1285.0]).count(), 2);
}

#[test]
fn deleted_objects_in_use_still_count_until_the_helper_releases_them() {
    for make in ["g.createProgram()", "g.createShader(g.VERTEX_SHADER)"] {
        let (mut js, host) = start();
        host.0.borrow_mut().retained = vec![1.0];
        let script = format!("var g = c.getContext('webgl'), first = {make};
            for (let i = 1; i < 1024; i++) {make};
            if (first instanceof WebGLProgram) g.deleteProgram(first); else g.deleteShader(first);
            {make} === null");
        assert_eq!(run(&mut js, &script), "true");
        host.0.borrow_mut().retained.clear();
        assert_eq!(run(&mut js, &format!("{make} !== null")), "true");
        assert_eq!(run(&mut js, make), "null");
    }
}

#[test]
fn failed_drawing_buffer_replacement_blocks_old_pixels() {
    // This host returns null for resize. Neither resizing nor transferring can
    // leave the previous drawing buffer available for readPixels.
    for replace in ["f.width = 4", "f.transferToImageBitmap()"] {
        let (mut js, host) = start();
        let script = format!(
            "var f = new OffscreenCanvas(4, 4), g = f.getContext('webgl');
             g.clear(g.COLOR_BUFFER_BIT); {replace};
             g.readPixels(0, 0, 1, 1, g.RGBA, g.UNSIGNED_BYTE, new Uint8Array(4));
             g.isContextLost() && g.createBuffer() === null"
        );
        assert_eq!(run(&mut js, &script), "true");
        assert_eq!(run(&mut js, "g.getError() === g.CONTEXT_LOST_WEBGL && g.getError() === g.NO_ERROR"), "true");
        let notes = host.0.borrow();
        assert_eq!(notes.calls.iter().filter(|c| c.0 == number("lose")).count(), 1);
        assert!(notes.calls.iter().any(|c| c.0 == number("resize")));
        assert!(!notes.calls.iter().any(|c| c.0 == number("readPixels")));
    }
}
