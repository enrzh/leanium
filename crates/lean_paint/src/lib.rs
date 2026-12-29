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
//!
//! # Animated pictures
//!
//! GIF, APNG and animated WebP files with at least two frames are animations
//! ([`ImageStore::animation_info`]). Painted as they are, they show their first
//! frame. To play one, the page driver (`lean_shell`'s session, or
//! `lean_window`'s page thread) does this, on the thread that owns the
//! [`ImageStore`]:
//!
//! 1. Once per frame it makes (and when a timer for an animation fires), it
//!    finds the animated images that are *painted*: image boxes that are in
//!    the document, not `display: none` or `visibility: hidden`, whose
//!    rectangle meets the viewport (plus a margin of a view), and of a tab that
//!    is shown. For each it asks
//!    `images.animate(id, now, Some((w, h)))`, where `now` is the time since
//!    any fixed start (a monotonic clock; the same one on every call), and
//!    `(w, h)` is the largest size in device pixels at which any of its boxes
//!    is painted. For all other animated images, and for all of them when the
//!    tab is hidden, it calls `animate(id, now, None)`; that frees the canvas
//!    and decodes nothing. It must do so at least once when an image leaves
//!    the view or the tab is hidden, not on every frame.
//! 2. Where [`AnimationStep::changed`] is `Some`, the boxes of that image have
//!    new pixels. The page driver asks layout for the boxes that show the
//!    image, maps the changed rectangle (natural pixels of the picture) to
//!    each box (scale by box size over natural size, round outwards), and
//!    marks that device rectangle dirty. Raster then repaints the tiles under
//!    it. The tiles' stamp must change for them (the images are new pixels
//!    under the same [`ImageId`]), and [`RasterAssets`] have to be taken again
//!    for the lists, since they hold the frame that was current. Nothing else
//!    is invalid: no layout, no style, no new display list.
//! 3. The driver keeps the smallest [`AnimationStep::next_due`] of all and
//!    sets one timer for it (the event loop's timer, not a thread per image).
//!    `None` means that picture needs no timer. When the timer fires: step 1.
//! 4. With `lean_window`, the hidden-tab state drops decoded images and calls
//!    [`ImageStore::purge_decoded`] (or the memory pressure handler
//!    [`ImageReclaim`] does); this drops the canvases as well, and the
//!    pictures show frame one until `animate` is called again, which it is as
//!    soon as they are visible. Time does not stop while an animation is hidden:
//!    when it comes back, the frame that is due then is shown.
//!
//! Memory per animated picture: the canvas, 4 bytes per pixel at the size it
//! is painted at (at most 64 MiB), the rectangle under a frame that is
//! disposed of by restoring (only for those), and while a frame is decoded
//! that frame, at the same size. The index of the frames takes about 60 bytes
//! per frame. [`ImageMemory::decoded_bytes`] includes the canvases. CPU: only
//! the frames that are due are decoded, at most 16 megapixels of frames per
//! call.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod anim;
mod avif;
mod canvas;
mod canvas2d;
mod clip_path;
mod palette;
mod path_box;
mod color;
mod decode;
mod display_list;
mod effects;
mod fallback;
mod features;
mod fonts;
mod geometry;
mod glyphs;
mod ico;
mod images;
mod ink;
mod installed;
mod isobmff;
mod jpeg;
mod nested;
mod opened;
mod pack;
pub mod pdf;
#[cfg(test)]
mod random;
mod raster;
mod reclaim;
mod scan;
mod scratch;
mod scrollbar;
mod shade;
mod shape;
mod shared;
mod sheet;
mod shrink;
mod svg;
mod svg_cost;
mod svg_css;
mod svg_depth;
mod svg_text;
mod svg_work;
mod tilestore;
mod vp8;
#[cfg(test)]
mod vp8_tests;
mod webfont;
pub mod webgl;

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
pub use clip_path::{has_small_arcs, ClipPart, ClipPath};
pub use path_box::svg_path_bounds;
pub use effects::{BlendMode, Filter};
pub use fallback::{ask_through, fallback_family};
pub use features::{FontFeature, FontVariation};
pub use fonts::{
    FontBudget, FontContext, FontFamily, FontId, FontMemory, FontMetrics, FontRequest, FontSynthesis,
    GenericFamily,
};
pub use geometry::{Affine, Color, CornerRadii, DeviceRect, Point, Rect};
pub use anim::PixelRect;
pub use ico::{ico_to_png, is_ico};
pub use images::{
    AnimationInfo, AnimationStep, DecodedImages, ImageError, ImageId, ImageMemory, ImageStore, LoopCount, Undecoded,
};
pub use ink::Ink;
pub use nested::NestedList;
pub use opened::find_fonts;
pub use raster::{clean_png, encode_png, encode_rgb, render, render_region, RenderError};
pub use reclaim::{FontReclaim, ImageReclaim};
pub use scrollbar::Scrollbar;
pub use shape::{graphemes, is_letter_end, visual_order, BaseDirection, Glyph, Orientation, ShapeOptions, ShapedRun};
pub use shared::{RasterAssets, Rasterizer};
pub use tilestore::{content_hash, SharedTile, TileStore, TileStoreStats};
pub use svg::{svg_reference_work, InlineSvg, IntrinsicSize};
pub use canvas::recycle;
pub use scratch::release_scratch;
pub use tiny_skia::Pixmap;
pub use fonts::is_font;
pub use webfont::{font_width, parse_unicode_range, unpack_font, width_rank, FaceMetrics, FontError, FontFace, FontFaceStyle};
