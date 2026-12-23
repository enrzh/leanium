//! `lean_shell`: loads a page and drives the Leanium pipeline.
//!
//! ```text
//! PageLoader::load (with scripts)  ->  style  ->  Renderer (layout seam)  ->  capture (PNG)
//! ```
//!
//! * [`PageLoader::load`] fetches the document, style sheets (with `@import`s)
//!   and images, the sub-resources in parallel on a bounded thread pool, and
//!   returns a [`LoadedPage`].
//!   The document is parsed as it arrives (`arrive.rs`, `feed.rs`), and what it
//!   needs is sent for at once (`loading.rs`). Scripts run where they stand
//!   (`scripts.rs`).
//! * [`security`] decides what may be loaded, read and run: origins, CORS,
//!   cookies, private networks, mixed content, integrity and content policies.
//! * [`style`] gives the [`StyleMap`](lean_style::StyleMap).
//! * [`default_renderer`] is the seam where `lean_layout` plugs in; until then
//!   a placeholder renderer draws the title and the body text.
//! * [`capture`] rasterises and encodes the PNG; [`stats_json`] builds the
//!   `--stats` report.
//!
//! The `leanium` binary in this crate wraps these steps.
#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod arrive;
mod canvas;
mod clock;
mod codestore;
mod computed;
mod css;
mod databases;
mod engine;
mod feed;
mod fonts;
mod frames;
mod images;
mod incremental;
mod json;
mod loader;
mod options;
mod page;
mod pipeline;
mod places;
mod pool;
mod relief;
mod render;
mod scan;
mod script_host;
mod scripts;
pub mod security;
pub mod session;
mod shadow;
mod stats;
mod svg;
pub mod sys;
mod urls;
mod warm;

pub use lean_js::use_lean_malloc;
pub use codestore::clear_data;
pub use databases::open_profile;
pub use images::pick_image_source;
pub use json::JsonObject;
pub use loader::{style, PageLoader};
pub use options::{LoadOptions, ScriptOptions, Until, Viewport};
pub use page::{
    LoadCounts, LoadedImage, LoadedImages, LoadedPage, PageError, ResourceError, ResourceKind,
    Timings,
};
pub use pipeline::{capture, Capture, CaptureError, CaptureOptions, CaptureTimings, MemoryUsage};
pub use relief::{relieve, relieve_with, Relief, Reliever};
pub use render::{default_renderer, placeholder_renderer, RenderOutput, Renderer};
pub use script_host::LayoutCost;
pub use scripts::{left_behind, ScriptReport, SettleReport, SettleRequest};
pub use shadow::ScopeCounts;
pub use stats::{stats_json, ProcessMemory, StatsInput};
pub use urls::{
    parse_input_url, parse_srcset, resolve_url, select_candidate, slot_width, Candidate, Descriptor,
};
