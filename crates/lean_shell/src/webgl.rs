//! The WebGL contexts of a page: hands the calls of script to `lean_paint`, which mirrors the types of `lean_js`.

use std::collections::HashMap;

use lean_js as js;
use lean_paint::webgl::{self as gl, Answer, Attributes, Call, Context, Data, Shown};

/// Contexts of one page. Each has buffers of its own, and a way to the graphics processor.
const MOST: usize = 8;

/// By the number of their canvas.
#[derive(Default)]
pub(crate) struct Contexts {
    list: HashMap<u32, Context>,
}

impl Contexts {
    pub fn open(&mut self, id: js::CanvasId, width: u32, height: u32, a: js::GlAttributes) -> Option<[u32; 2]> {
        // The one that was lost goes first.
        self.list.remove(&id.0);
        if !gl::available() || self.list.len() >= MOST {
            return None;
        }
        let has = Attributes { alpha: a.alpha, depth: a.depth, stencil: a.stencil, premultiplied: a.premultiplied, preserve: a.preserve };
        let context = Context::new(width, height, has)?;
        let (width, height) = context.size();
        self.list.insert(id.0, context);
        Some([width, height])
    }

    pub fn close(&mut self, id: js::CanvasId) {
        self.list.remove(&id.0);
    }

    /// Bytes that they hold.
    pub fn bytes(&self) -> usize {
        self.list.values().map(Context::bytes).sum()
    }

    pub fn call(&mut self, id: js::CanvasId, call: u32, numbers: &[f64], data: js::GlData) -> js::GlAnswer {
        let (Some(context), Some(call)) = (self.list.get_mut(&id.0), Call::new(call)) else { return js::GlAnswer::None };
        let data = match data {
            js::GlData::None => Data::None,
            js::GlData::Bytes(b) => Data::Bytes(b),
            js::GlData::Text(t) => Data::Text(t),
        };
        match context.call(call, numbers, data) {
            Answer::None => js::GlAnswer::None,
            Answer::Bool(v) => js::GlAnswer::Bool(v),
            Answer::Number(v) => js::GlAnswer::Number(v),
            Answer::Numbers(v) => js::GlAnswer::Numbers(v),
            Answer::Text(v) => js::GlAnswer::Text(v),
            Answer::Bytes(v) => js::GlAnswer::Bytes(v),
            Answer::Info(name, size, kind) => js::GlAnswer::Info(name, size, kind),
        }
    }

    /// What was drawn since the last time, and whether the context still works.
    pub fn show(&mut self, id: js::CanvasId) -> (Option<Shown>, bool) {
        let Some(context) = self.list.get_mut(&id.0) else { return (None, false) };
        let shown = context.show();
        (shown, !context.is_lost())
    }

    /// The page was painted.
    pub fn painted(&mut self) {
        self.list.values_mut().for_each(Context::painted);
    }
}
