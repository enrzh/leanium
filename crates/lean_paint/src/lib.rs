//! `lean_paint`: fonts, images, display lists and the software rasteriser.
//!
//! The crate sits after layout in the pipeline (see `ARCHITECTURE.md`):
//!
//! 1. Layout measures text with [`FontContext::shape`], which returns
//!    [`ShapedRun`]s, and image sizes with [`ImageStore::size`].
//! 2. It then records a [`DisplayList`] in CSS pixels, y pointing down.
//! 3. [`render`] (or [`render_region`] for one tile) turns the list into a
//!    premultiplied RGBA [`Pixmap`]; [`encode_png`] writes that out.
//!
//! All caches live in [`FontContext`] and [`ImageStore`]. Each has a byte
//! budget, and `memory_usage()` reports what it holds.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod display_list;
mod fonts;
mod geometry;
mod glyphs;
mod images;
mod raster;
mod shape;

pub use display_list::{
    linear_gradient_line, Border, BorderSide, BoxShadow, Command, Decoration, DecorationLines,
    DisplayList, GradientStop, ImageDraw, LineStyle, LinearGradient, PositionedGlyph, RoundedRect,
    Sampling, TextRun,
};
pub use fonts::{
    FontBudget, FontContext, FontFamily, FontId, FontMemory, FontMetrics, FontRequest,
    GenericFamily,
};
pub use geometry::{Affine, Color, CornerRadii, DeviceRect, Point, Rect};
pub use images::{ImageError, ImageId, ImageMemory, ImageStore};
pub use raster::{encode_png, render, render_region, RenderError};
pub use shape::{visual_order, BaseDirection, Glyph, ShapeOptions, ShapedRun};
pub use tiny_skia::Pixmap;
