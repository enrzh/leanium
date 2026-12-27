//! The canvases of a worker, on its thread. No element shows them: their pictures go to the page as messages, or not at all.
//! Text has the fonts of the system, not those that the page has loaded.

use std::rc::Rc;

use lean_js::{CanvasCommand, CanvasFont, CanvasHost, CanvasId, CanvasTextMetrics, GlAnswer, GlAttributes, GlData, WorkerCanvases};
use lean_paint::{FontContext, ImageStore};

use crate::canvas::{measure, Canvases};
use crate::security::Origin;

struct Own {
    canvases: Canvases,
    /// Looked for when the first text is drawn.
    fonts: Option<FontContext>,
    origin: Origin,
}

/// For [`worker_canvases`](lean_js::JsHost::worker_canvases). Costs nothing before the first canvas.
pub(crate) fn of(origin: Origin) -> WorkerCanvases {
    let make = move || {
        let canvases = Canvases::new(Rc::new(ImageStore::new(0)));
        Box::new(Own { canvases, fonts: None, origin }) as Box<dyn CanvasHost>
    };
    WorkerCanvases { make: Box::new(make), webgl: lean_gpu::available() }
}

impl CanvasHost for Own {
    fn canvas_open(&mut self, id: CanvasId, width: u32, height: u32) -> bool {
        self.canvases.open(id, None, width, height)
    }

    fn canvas_draw(&mut self, id: CanvasId, commands: Vec<CanvasCommand>) {
        let fonts = self.fonts.get_or_insert_with(FontContext::new);
        self.canvases.draw(id, commands, fonts, &|_| None);
        // Nobody paints them.
        self.canvases.take_damage();
    }

    fn canvas_close(&mut self, id: CanvasId) {
        self.canvases.close(id);
    }

    fn canvas_read(&mut self, id: CanvasId, area: [u32; 4]) -> Option<Vec<u8>> {
        self.canvases.read(id, area)
    }

    fn canvas_write(&mut self, id: CanvasId, area: [u32; 4], pixels: &[u8]) {
        self.canvases.write(id, area, pixels);
        self.canvases.take_damage();
    }

    fn canvas_encode(&mut self, id: CanvasId, kind: &str, quality: Option<f64>) -> Option<(String, Vec<u8>)> {
        self.canvases.encode(id, kind, quality)
    }

    fn canvas_decode(&mut self, id: CanvasId, file: &[u8], max_pixels: usize) -> Option<(u32, u32)> {
        self.canvases.decode(id, file, max_pixels)
    }

    fn measure_text(&mut self, text: &str, font: &CanvasFont) -> Option<CanvasTextMetrics> {
        Some(measure(self.fonts.get_or_insert_with(FontContext::new), text, font))
    }

    fn webgl_open(&mut self, id: CanvasId, width: u32, height: u32, attributes: GlAttributes) -> Option<[u32; 2]> {
        self.canvases.webgl_open(id, width, height, attributes, &self.origin)
    }

    fn webgl(&mut self, id: CanvasId, call: u32, numbers: &[f64], data: GlData) -> GlAnswer {
        self.canvases.webgl(id, call, numbers, data)
    }

    fn webgl_show(&mut self, id: CanvasId) -> bool {
        let works = self.canvases.webgl_show(id);
        self.canvases.take_damage();
        works
    }
}
