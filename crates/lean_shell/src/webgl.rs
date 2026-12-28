//! The WebGL contexts of a page: hands the calls of script to `lean_gpu`, which has the process that draws. The types of `lean_js` mirror
//! those of `lean_paint`.

use std::collections::HashMap;

use lean_gpu::{Context, Look, MOST};
use lean_js as js;
use lean_paint::webgl::{Answer, Call, Data};
use lean_paint::CanvasStore;

use crate::security::Origin;

/// What hung the graphics processor, or had it fail, does so again: until the browser ends, its site gets no other
/// context, see `lean_gpu`. A site and not only an origin, as a page can make as many of those as it likes.
/// All documents with an opaque origin count as one, for the same reason.
fn site_of(origin: &Origin) -> String {
    if origin.is_opaque() { String::new() } else { origin.site() }
}

/// By the number of their canvas.
#[derive(Default)]
pub(crate) struct Contexts {
    list: HashMap<u32, Context>,
    /// One of them had trouble: the page gets no more, for whatever site.
    trouble: bool,
}

impl Contexts {
    pub fn open(&mut self, id: js::CanvasId, width: u32, height: u32, a: js::GlAttributes, origin: &Origin) -> Option<[u32; 2]> {
        // The one that was lost goes first.
        self.close(id);
        if !lean_gpu::available() || self.trouble || self.list.len() >= MOST {
            return None;
        }
        // Even when failIfMajorPerformanceCaveat is set, the only path here is
        // native Metal on Apple silicon. Context::open has no software fallback.
        let js::GlAttributes { alpha, depth, stencil, premultiplied, preserve, smooth, is_two, .. } = a;
        let look = Look { alpha, depth, stencil, premultiplied, preserve, smooth, is_two };
        let context = Context::open(width, height, look, &site_of(origin))?;
        let (width, height) = context.size();
        self.list.insert(id.0, context);
        Some([width, height])
    }

    pub fn close(&mut self, id: js::CanvasId) {
        self.trouble |= self.list.remove(&id.0).is_some_and(|context| context.had_trouble());
    }

    /// Bytes that they hold.
    pub fn bytes(&self) -> usize {
        self.list.values().map(Context::bytes).sum()
    }

    pub fn call(&mut self, id: js::CanvasId, call: u32, numbers: &[f64], data: js::GlData) -> js::GlAnswer {
        let (Some(context), Some(call)) = (self.list.get_mut(&id.0), Call::new(call)) else { return js::GlAnswer::None };
        if call == Call::isContextLost {
            return js::GlAnswer::Bool(context.poll_loss());
        }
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

    /// Puts on its canvas what was drawn since the last time. Returns whether there was anything, and whether presentation is complete.
    pub fn show(&mut self, id: js::CanvasId, store: &mut CanvasStore) -> (bool, bool) {
        let Some(context) = self.list.get_mut(&id.0) else { return (false, false) };
        let shown = match context.show() {
            Some(frame) => {
                store.fill(id.0, [0, 0, frame.width, frame.height], frame.premultiplied, |y, row| frame.row(y, row));
                true
            }
            None => false,
        };
        self.trouble |= context.had_trouble();
        (shown, !context.is_lost() && !context.pending_picture())
    }

    /// The page was painted.
    pub fn painted(&mut self) {
        self.list.values_mut().for_each(Context::painted);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_opaque_origins_are_one_site() {
        let of = |url: &str| site_of(&Origin::of(&url.parse().unwrap()));
        assert_eq!(of("https://a.trouble.test/x"), of("https://b.trouble.test/"));
        assert_ne!(of("https://a.trouble.test/"), of("https://other.test/"));
        assert_eq!(site_of(&Origin::opaque()), site_of(&Origin::opaque()));
    }
}
