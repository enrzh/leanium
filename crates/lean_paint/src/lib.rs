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
//! To paint on other threads, wrap the list in an `Arc`, collect what it needs
//! in [`RasterAssets`] on the thread that made it, and give both to a
//! [`Rasterizer`] per thread. Font files and encoded images are shared; every
//! rasteriser has its own glyph cache, and all of them share [`DecodedImages`].
//!
//! Otherwise all caches live in [`FontContext`] and [`ImageStore`]. Each has a byte
//! budget, and `memory_usage()` reports what it holds.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod canvas;
mod canvas2d;
mod clip_path;
mod color;
mod decode;
mod display_list;
mod effects;
mod fonts;
mod geometry;
mod glyphs;
mod images;
mod jpeg;
mod nested;
mod opened;
mod pack;
mod raster;
mod reclaim;
mod scan;
mod scratch;
mod scrollbar;
mod shade;
mod shape;
mod shared;
mod shrink;
mod svg;
mod svg_depth;
mod svg_text;
mod webfont;

pub use display_list::{
    background_tiling, linear_gradient_line, radial_gradient_radii, Backdrop, BackgroundRepeat,
    Border, BorderSide, BoxShadow, Command, Decoration, DecorationLines, DisplayList, Gradient,
    GradientKind, GradientStop, ImageDraw, LineStyle, LinearGradient, MaskComposite, MaskImage,
    MaskLayer, MaskMode, MaskPart, PositionedGlyph, RadialExtent, RoundedRect, Sampling, TextRun,
    TiledImage, Tiling,
};
pub use canvas2d::{
    measure_canvas_text, CanvasCommand, CanvasComposite, CanvasFont, CanvasGradient,
    CanvasGradientKind, CanvasLine, CanvasMemory, CanvasPaint, CanvasPath, CanvasResources,
    CanvasStore, CanvasSurface, CanvasTextMetrics, CanvasVerb,
};
pub use clip_path::{ClipPart, ClipPath};
pub use effects::{BlendMode, Filter};
pub use fonts::{
    FontBudget, FontContext, FontFamily, FontId, FontMemory, FontMetrics, FontRequest, FontSynthesis,
    GenericFamily,
};
pub use geometry::{Affine, Color, CornerRadii, DeviceRect, Point, Rect};
pub use images::{DecodedImages, ImageError, ImageId, ImageMemory, ImageStore, Undecoded};
pub use nested::NestedList;
pub use raster::{encode_png, render, render_region, RenderError};
pub use reclaim::{FontReclaim, ImageReclaim};
pub use scrollbar::Scrollbar;
pub use shape::{visual_order, BaseDirection, Glyph, Orientation, ShapeOptions, ShapedRun};
pub use shared::{RasterAssets, Rasterizer};
pub use svg::{InlineSvg, IntrinsicSize};
pub use canvas::recycle;
pub use scratch::release_scratch;
pub use tiny_skia::Pixmap;
pub use webfont::{parse_unicode_range, unpack_font, FontError, FontFace, FontFaceStyle};
