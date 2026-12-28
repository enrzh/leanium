//! `lean_shell`: loads a page and drives the Leanium pipeline.
//!
//! ```text
//! PageLoader::load (with scripts)  ->  style  ->  Renderer (layout)  ->  capture (PNG)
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
//! * [`default_renderer`] lays the page out with `lean_layout` and records what
//!   there is to paint. [`placeholder_renderer`] draws only the title and the
//!   text, for tests that must not depend on layout.
//! * [`capture`] rasterises and encodes the PNG; [`stats_json`] builds the
//!   `--stats` report.
//! * [`session::PageSession`] is a page that someone looks at and uses, for the
//!   window. It loads the same way and then stays: scripts run on, and what they
//!   change is brought to the screen.
//!
//! The `leanium` binary in this crate wraps the steps of a capture.
#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod arrive;
pub mod bars;
pub mod blocker;
mod call_media;
mod call_pictures;
mod calls;
mod canvas;
pub mod clipboard;
mod clips;
mod clock;
mod codecs;
pub mod controls;
mod codestore;
mod computed;
mod css;
mod databases;
pub mod dialogs;
pub mod download;
mod engine;
pub mod far;
mod feed;
mod fonts;
mod frames;
mod images;
mod incremental;
mod jitter;
mod json;
mod link_sheets;
mod live_play;
mod loader;
mod film;
mod fmp4;
mod held;
mod hls;
mod matroska;
mod media;
mod mp4;
mod mse;
mod mse_play;
mod ogg;
mod open_files;
mod options;
mod page;
mod paper_fields;
mod paper_page;
mod paper_text;
mod past;
mod pdf;
mod picture_page;
mod pictures;
mod playlists;
mod pipeline;
mod places;
mod range_rects;
pub mod prints;
mod pseudo_values;
mod pool;
mod relief;
mod render;
mod scan;
mod script_fonts;
mod script_host;
mod stream;
mod scripts;
mod source_text;
pub mod security;
mod segments;
mod small;
mod service;
pub mod session;
pub mod settings;
mod shadow;
mod stats;
mod svg;
mod svg_parts;
pub mod sys;
mod threads;
mod timelines;
mod recorder;
mod tracks;
mod ts;
mod urls;
mod warm;
mod watchdog;
mod web_audio;
mod web_moves;
mod web_storage;
mod webgl;
mod worker_canvas;
mod webm;

pub use lean_js::use_lean_malloc;
pub use calls::calls_stay_home;
pub use codestore::clear_data;
pub use databases::{new_key, open_profile};
pub use images::pick_image_source;
pub use json::JsonObject;
pub use loader::{style, PageLoader};
pub use options::{resolver, LoadOptions, ScriptOptions, Until, Viewport};
pub use page::{
    LoadCounts, LoadedImage, LoadedImages, LoadedPage, PageError, ResourceError, ResourceKind,
    Timings,
};
pub use pdf::{of_pictures as pdf_of_pictures, PicturePdf};
pub use pipeline::{capture, Capture, CaptureError, CaptureOptions, CaptureTimings, MemoryUsage};
pub use relief::{relieve, relieve_with, Relief, Reliever};
pub use render::{default_renderer, placeholder_renderer, RenderOutput, Renderer};
pub use script_host::LayoutCost;
pub use media::use_sound;
pub use service::{service_windows, ServiceWindows, WindowAction, service_workers_apart, work_as_service_worker, Reports, ServiceStarter, Workshop};
pub use scripts::{left_behind, Left, ScriptReport, SettleReport, SettleRequest};
pub use shadow::ScopeCounts;
pub use stats::{stats_json, ProcessMemory, StatsInput};
pub use web_storage::TabStorage;
pub use lean_gpu::{allow as allow_webgl, available as has_webgl, SUPPORTED as WEBGL_SUPPORTED};
pub use urls::{
    parse_input_url, parse_srcset, resolve_url, select_candidate, slot_width, Candidate, Descriptor,
};
