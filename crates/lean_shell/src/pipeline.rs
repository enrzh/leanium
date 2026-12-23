//! From a loaded page to PNG bytes, with timings and memory figures.

use std::fmt;
use std::time::{Duration, Instant};

use lean_dom::MemoryReport;
use lean_paint::{encode_png, render, Color, FontContext, FontMemory, ImageMemory};
use lean_style::{StyleMap, StyleMemory};

use crate::options::Viewport;
use crate::page::LoadedPage;
use crate::render::Renderer;

/// Largest screenshot, in device pixels per side.
const MAX_SIDE: u32 = 32_000;
/// Largest screenshot area in device pixels (below `lean_paint`'s own limit).
const MAX_AREA: u64 = 100_000_000;

/// How to capture.
#[derive(Clone, Copy, Debug)]
pub struct CaptureOptions {
    /// Viewport; its width and device pixel ratio decide the image width.
    pub viewport: Viewport,
    /// Capture the whole document height, not just the viewport.
    pub full_page: bool,
    /// Colour behind the page.
    pub background: Color,
}

/// Stage times of a capture.
#[derive(Clone, Copy, Debug, Default)]
pub struct CaptureTimings {
    /// Layout and display-list recording (the renderer).
    pub layout: Duration,
    /// Rasterising.
    pub paint: Duration,
    /// PNG encoding.
    pub encode: Duration,
}

/// Bytes held by each crate's data, taken while everything is alive.
#[derive(Clone, Copy, Debug, Default)]
pub struct MemoryUsage {
    /// The DOM.
    pub dom: MemoryReport,
    /// Computed styles.
    pub styles: StyleMemory,
    /// Encoded and decoded images.
    pub images: ImageMemory,
    /// Fonts and glyphs.
    pub fonts: FontMemory,
    /// The display list.
    pub display_list: usize,
}

/// A rendered page.
pub struct Capture {
    /// The PNG file.
    pub png: Vec<u8>,
    /// Width in device pixels.
    pub width: u32,
    /// Height in device pixels.
    pub height: u32,
    /// Document height in CSS px as the renderer reported it.
    pub content_height: f32,
    /// Stage times.
    pub timings: CaptureTimings,
    /// Memory by category.
    pub memory: MemoryUsage,
    /// Non-fatal remarks (for example a clamped full-page height).
    pub notes: Vec<String>,
}

/// Why nothing was captured.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaptureError(pub String);

impl fmt::Display for CaptureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CaptureError {}

/// Runs the renderer, rasterises the list and encodes a PNG. Afterwards the
/// styles are those that the picture shows, with `@container` rules applied.
pub fn capture(
    page: &LoadedPage,
    styles: &mut StyleMap,
    renderer: Renderer,
    fonts: &mut FontContext,
    opts: &CaptureOptions,
) -> Result<Capture, CaptureError> {
    let vp = opts.viewport;
    let scale = vp.device_pixel_ratio;
    if !(scale.is_finite() && scale > 0.0) {
        return Err(CaptureError("scale must be a positive number".into()));
    }
    let mut notes = Vec::new();

    let t = Instant::now();
    if opts.full_page {
        page.scroll.set((0.0, 0.0));
    }
    let out = renderer(page, styles, fonts, vp);
    let layout = t.elapsed();

    let css_height = if opts.full_page {
        out.content_height.max(vp.height)
    } else {
        vp.height
    };
    let to_px = |css: f32| (css * scale).ceil().max(1.0).min(MAX_SIDE as f32) as u32;
    let width = to_px(vp.width);
    let mut height = to_px(css_height);
    if u64::from(width) * u64::from(height) > MAX_AREA {
        let clamped = (MAX_AREA / u64::from(width)).max(1) as u32;
        notes.push(format!("page height clamped from {height} to {clamped} device pixels"));
        height = clamped;
    } else if height == MAX_SIDE && css_height * scale > MAX_SIDE as f32 {
        notes.push(format!("page height clamped to {MAX_SIDE} device pixels"));
    }

    let t = Instant::now();
    let pixmap = render(&out.list, &page.images.store, fonts, width, height, scale, opts.background)
        .map_err(|e| CaptureError(format!("rendering failed: {e}")))?;
    let paint = t.elapsed();

    let t = Instant::now();
    let png = encode_png(&pixmap);
    let encode = t.elapsed();

    let memory = MemoryUsage {
        dom: page.document.memory_usage(),
        styles: styles.memory_usage(),
        images: page.images.store.memory_usage(),
        fonts: fonts.memory_usage(),
        display_list: out.list.memory_usage(),
    };
    Ok(Capture {
        png,
        width,
        height,
        content_height: out.content_height,
        timings: CaptureTimings { layout, paint, encode },
        memory,
        notes,
    })
}
