//! The canvases of a worker. They are with a host of their own, which is made on the thread of the worker when script opens the
//! first: the page is not asked, and most workers have none.

use crate::canvas::{CanvasCommand, CanvasFont, CanvasId, CanvasTextMetrics};
use crate::webgl::{GlAnswer, GlAttributes, GlData};

/// What a worker draws with. The methods are those of [`JsHost`](crate::JsHost) with the same names, but there are no elements.
#[allow(missing_docs)]
pub trait CanvasHost {
    fn canvas_open(&mut self, id: CanvasId, width: u32, height: u32) -> bool;
    fn canvas_draw(&mut self, id: CanvasId, commands: Vec<CanvasCommand>);
    fn canvas_close(&mut self, id: CanvasId);
    fn canvas_read(&mut self, id: CanvasId, area: [u32; 4]) -> Option<Vec<u8>>;
    fn canvas_write(&mut self, id: CanvasId, area: [u32; 4], pixels: &[u8]);
    fn canvas_encode(&mut self, id: CanvasId, kind: &str, quality: Option<f64>) -> Option<(String, Vec<u8>)>;
    fn canvas_decode(&mut self, id: CanvasId, file: &[u8], max_pixels: usize) -> Option<(u32, u32)>;
    fn measure_text(&mut self, text: &str, font: &CanvasFont) -> Option<CanvasTextMetrics>;
    fn webgl_open(&mut self, id: CanvasId, width: u32, height: u32, attributes: GlAttributes) -> Option<[u32; 2]>;
    fn webgl(&mut self, id: CanvasId, call: u32, numbers: &[f64], data: GlData) -> GlAnswer;
    fn webgl_show(&mut self, id: CanvasId) -> bool;
}

/// Makes the canvases of a worker, see [`JsHost::worker_canvases`](crate::JsHost::worker_canvases).
pub struct WorkerCanvases {
    /// Called once at most, on the thread of the worker.
    pub make: Box<dyn FnOnce() -> Box<dyn CanvasHost> + Send>,
    /// Whether there is WebGL, as [`JsHost::draws_webgl`](crate::JsHost::draws_webgl) says.
    pub webgl: bool,
}

/// What a worker has of that.
pub(crate) enum Canvases {
    None,
    NotYet(WorkerCanvases),
    Made(Box<dyn CanvasHost>, bool),
}

impl Canvases {
    pub fn new(given: Option<WorkerCanvases>) -> Canvases {
        given.map_or(Canvases::None, Canvases::NotYet)
    }

    pub fn is_there(&self) -> bool {
        !matches!(self, Canvases::None)
    }

    pub fn has_webgl(&self) -> bool {
        matches!(self, Canvases::NotYet(WorkerCanvases { webgl: true, .. }) | Canvases::Made(_, true))
    }

    /// Makes it if need be.
    pub fn host(&mut self) -> Option<&mut dyn CanvasHost> {
        if let Canvases::NotYet(_) = self {
            if let Canvases::NotYet(given) = std::mem::replace(self, Canvases::None) {
                *self = Canvases::Made((given.make)(), given.webgl);
            }
        }
        match self {
            Canvases::Made(host, _) => Some(&mut **host),
            _ => None,
        }
    }
}
