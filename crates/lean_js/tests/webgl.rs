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
    lost: bool,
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
    fn canvas_open(&mut self, _: CanvasId, _: Option<NodeId>, _: u32, _: u32) -> bool {
        true
    }
    fn draws_webgl(&mut self) -> bool {
        true
    }
    fn webgl_open(&mut self, id: CanvasId, width: u32, height: u32, a: GlAttributes) -> Option<[u32; 2]> {
        self.0.borrow_mut().opened.push((id.0, width, height, a));
        Some([width, height])
    }
    fn webgl(&mut self, _: CanvasId, call: u32, numbers: &[f64], data: GlData) -> GlAnswer {
        self.0.borrow_mut().calls.push((call, numbers.to_vec(), data));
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
        !n.lost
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
            ("var d = document.createElement('canvas'); d.getContext('2d'); d.getContext('webgl')", "null"),
            ("new OffscreenCanvas(1, 1).getContext('webgl')", "null"),
            ("var a = g.getContextAttributes(); [a.alpha, a.depth, a.stencil, a.antialias].join()", "false,true,false,false"),
            ("[g.drawingBufferWidth, g.drawingBufferHeight, String(g)].join()", "8,4,[object WebGLRenderingContext]"),
            ("try { new WebGLRenderingContext() } catch (e) { e.name }", "TypeError"),
        ],
    );
    let (_, w, h, a) = host.0.borrow().opened[0];
    assert_eq!((w, h, a.alpha, a.depth, a.premultiplied, a.preserve), (8, 4, false, true, true, false));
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

#[test]
fn a_context_can_be_lost_and_come_back() {
    let (mut js, host) = start();
    run(
        &mut js,
        "var g = c.getContext('webgl'), seen = [];
         c.addEventListener('webglcontextlost', (e) => { seen.push(e.type, e instanceof WebGLContextEvent); e.preventDefault(); });
         c.addEventListener('webglcontextrestored', (e) => seen.push(e.type, g.isContextLost()));
         var x = g.getExtension('WEBGL_lose_context'); x.loseContext(); 0",
    );
    js.run_until_idle(Duration::from_secs(1));
    check(&mut js, &[("seen.join()", "webglcontextlost,true"), ("g.isContextLost() + ',' + g.getParameter(1)", "true,null")]);
    run(&mut js, "seen = []; x.restoreContext(); 0");
    js.run_until_idle(Duration::from_secs(1));
    check(&mut js, &[("seen.join()", "webglcontextrestored,false")]);
    // The host loses it.
    host.0.borrow_mut().lost = true;
    run(&mut js, "seen = []; g.clear(g.COLOR_BUFFER_BIT); 0");
    js.run_until_idle(Duration::from_secs(1));
    check(&mut js, &[("seen.join() + g.isContextLost()", "webglcontextlost,truetrue")]);
}
