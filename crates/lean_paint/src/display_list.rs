//! The display list: a flat list of small paint commands.
//!
//! Commands, text and boxes are packed into one byte stream (see `pack.rs`);
//! rarer things (images, gradients, ...) sit in a side table of their kind.
//! All of it is on page-backed memory, which goes back to the system when the
//! list is dropped. The accessors for commands, text runs, glyphs, borders and
//! rounded boxes unpack the whole list once and keep the result, so they are
//! for tools, tests and small lists. Painting does not use them.

use crate::clip_path::ClipPath;
use crate::effects::{BlendMode, Filter};
use crate::fonts::FontId;
use crate::geometry::{Affine, Color, CornerRadii, DeviceRect, Point, Rect};
use crate::glyphs::QuickState;
use crate::images::ImageId;
use crate::nested::{around, NestedList, MAX_NESTED};
use crate::raster::Skipping;
use crate::pack::{intern, intern_border, KnownStyles, BorderStyle, Chunk, Commands, Glyphs, NewRun, Stream, TextStyle};
use crate::shape::ShapedRun;
use lean_mem::PageVec;
use std::collections::HashMap;
use std::ops::BitOr;
use std::sync::{Arc, OnceLock};

/// What a pair of commands encloses. Each kind has a stack of its own.
#[derive(Clone, Copy, PartialEq)]
enum Range {
    Clip,
    Group,
    Transform,
}

impl Command {
    /// The kind of range that it opens (`true`) or closes.
    fn range(&self) -> Option<(Range, bool)> {
        Some(match self {
            Self::PushClipRect(_) | Self::PushClipRoundedRect(_) | Self::PushClipPath(_) => (Range::Clip, true),
            Self::PushOpacity(_) | Self::PushMask(_) | Self::PushFilter(_) | Self::PushBlend(_) => (Range::Group, true),
            Self::PushTransform(_) => (Range::Transform, true),
            Self::PopClip => (Range::Clip, false),
            Self::PopLayer => (Range::Group, false),
            Self::PopTransform => (Range::Transform, false),
            _ => return None,
        })
    }

    /// 1 if it opens a range of any kind, -1 if it closes one.
    fn nesting(&self) -> i32 {
        self.range().map_or(0, |(_, opens)| if opens { 1 } else { -1 })
    }
}

/// Follows which ranges are open.
#[derive(Clone, Default)]
struct Nesting {
    open: Vec<Range>,
    crossed: bool,
}

impl Nesting {
    fn follow<'a>(mut self, commands: impl IntoIterator<Item = &'a Command>) -> Self {
        commands.into_iter().for_each(|c| self.see(c));
        self
    }

    fn see(&mut self, command: &Command) {
        match command.range() {
            Some((range, true)) => self.open.push(range),
            Some((range, false)) => self.crossed |= self.open.pop() != Some(range),
            None => {}
        }
    }

    /// Whether each range has ended, inside of the one around it.
    fn is_whole(&self) -> bool {
        self.open.is_empty() && !self.crossed
    }
}

/// One paint command. Numbers in tuple variants index the side table that the
/// matching accessor of [`DisplayList`] reads.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Command {
    /// Fills a rectangle, snapped to device pixels.
    FillRect(Rect, Color),
    /// Fills entry `.0` of [`DisplayList::rounded_rects`].
    FillRoundedRect(u32, Color),
    /// Draws entry `.0` of [`DisplayList::borders`].
    Border(u32),
    /// Draws entry `.0` of [`DisplayList::text_runs`].
    TextRun(u32),
    /// Draws entry `.0` of [`DisplayList::images`].
    Image(u32),
    /// Draws entry `.0` of [`DisplayList::gradients`].
    LinearGradient(u32),
    /// Draws entry `.0` of [`DisplayList::shadows`].
    BoxShadow(u32),
    /// Intersects the clip with a rectangle.
    PushClipRect(Rect),
    /// Intersects the clip with entry `.0` of [`DisplayList::rounded_rects`].
    PushClipRoundedRect(u32),
    /// Intersects the clip with entry `.0` of [`DisplayList::clip_paths`].
    PushClipPath(u32),
    /// Undoes the last clip.
    PopClip,
    /// Starts a group that is composited with this opacity.
    PushOpacity(f32),
    /// Composites the last group.
    PopLayer,
    /// Applies entry `.0` of [`DisplayList::transforms`] inside the current transform.
    PushTransform(u32),
    /// Undoes the last transform.
    PopTransform,
    /// Draws entry `.0` of [`DisplayList::inset_shadows`].
    InsetShadow(u32),
    /// Draws entry `.0` of [`DisplayList::any_gradients`].
    Gradient(u32),
    /// Draws entry `.0` of [`DisplayList::tiled_images`].
    TiledImage(u32),
    /// Starts a group that is composited through mask `.0`, whose layers
    /// [`DisplayList::mask_parts`] lists. [`PopLayer`](Self::PopLayer) ends it.
    PushMask(u32),
    /// Starts a group that goes through the filters `.0`, which
    /// [`DisplayList::filters`] lists. [`PopLayer`](Self::PopLayer) ends it.
    PushFilter(u32),
    /// Starts a group that is mixed with what is below it. Ends the same way.
    /// [`BlendMode::Normal`] only keeps blending inside of it.
    PushBlend(BlendMode),
    /// Filters what is there already; entry `.0` of [`DisplayList::backdrops`].
    Backdrop(u32),
    /// Draws entry `.0` of [`DisplayList::nested_lists`].
    List(u32),
}

/// A filter for what is below a box (CSS `backdrop-filter`).
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Backdrop {
    /// Groups of this box whose surfaces have yet to receive the backdrop.
    pub groups: u8,
    /// The box.
    pub shape: RoundedRect,
    /// How much of the result covers the original.
    pub opacity: f32,
    /// The number of the filters, for [`DisplayList::filters`].
    pub filters: u32,
}

/// A rectangle with rounded corners.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct RoundedRect {
    /// The box.
    pub rect: Rect,
    /// Its corner radii.
    pub radii: CornerRadii,
}

/// How a border side or a text decoration line is drawn.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum LineStyle {
    /// One continuous line.
    #[default]
    Solid,
    /// Dashes.
    Dashed,
    /// Dots.
    Dotted,
    /// Two parallel lines.
    Double,
    /// A wave. Only for text decorations; borders draw it solid.
    Wavy,
}

/// One side of a border. A width of zero means no border on that side.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct BorderSide {
    /// Width in CSS pixels.
    pub width: f32,
    /// Colour.
    pub color: Color,
    /// Style.
    pub style: LineStyle,
}

impl BorderSide {
    /// Creates a border side.
    pub const fn new(width: f32, color: Color, style: LineStyle) -> Self {
        Self {
            width,
            color,
            style,
        }
    }
}

/// A box border, drawn inside `rect`.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Border {
    /// The border box.
    pub rect: Rect,
    /// Outer corner radii.
    pub radii: CornerRadii,
    /// Top, right, bottom and left sides.
    pub sides: [BorderSide; 4],
}

/// A glyph and its offset from the run's baseline origin.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct PositionedGlyph {
    /// Horizontal offset.
    pub x: f32,
    /// Vertical offset, positive is down.
    pub y: f32,
    /// Glyph id in the run's font.
    pub id: u16,
}

/// Which decoration lines to draw. Combine with `|`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct DecorationLines(u8);

impl DecorationLines {
    /// No line.
    pub const NONE: Self = Self(0);
    /// A line under the text.
    pub const UNDERLINE: Self = Self(1);
    /// A line over the text.
    pub const OVERLINE: Self = Self(2);
    /// A line through the text.
    pub const LINE_THROUGH: Self = Self(4);

    /// True if all lines in `other` are set.
    pub fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
}

impl BitOr for DecorationLines {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

/// Text decoration for a run. Positions come from the font.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Decoration {
    /// The lines to draw.
    pub lines: DecorationLines,
    /// Their colour.
    pub color: Color,
    /// Their style.
    pub style: LineStyle,
    /// Thickness in CSS pixels, or `None` to use the font's.
    pub thickness: Option<f32>,
    /// From the baseline down to the upper edge of the underline, or `None`
    /// to put it where the font wants it.
    pub offset: Option<f32>,
    /// Under- and overlines leave out what the glyphs of the run would cross
    /// (CSS `text-decoration-skip-ink`).
    pub skip_ink: bool,
}

/// A run of glyphs in one font, size and colour.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct TextRun {
    /// The font.
    pub font: FontId,
    /// Font size in CSS pixels.
    pub size: f32,
    /// Text colour. Colour glyphs only use its alpha.
    pub color: Color,
    /// Left end of the baseline.
    pub origin: Point,
    /// Total advance; the length of decoration lines.
    pub width: f32,
    /// Where the run is in the stream, or the first of the unpacked glyphs.
    pub(crate) glyph_start: u32,
    pub(crate) glyph_len: u32,
    /// Smallest and largest glyph offset, for culling.
    pub(crate) min: Point,
    pub(crate) max: Point,
    /// Index into the text styles.
    pub(crate) decoration: u32,
    /// If this is not zero, the outlines of the glyphs are drawn, this wide,
    /// and not what is inside of them.
    pub stroke: f32,
}

/// How image pixels are filtered when scaled.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Sampling {
    /// Smooth scaling (CSS `image-rendering: auto`).
    #[default]
    Smooth,
    /// Nearest neighbour (CSS `image-rendering: pixelated`).
    Pixelated,
}

/// An image placement.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct ImageDraw {
    /// The image.
    pub image: ImageId,
    /// Where to draw it.
    pub dest: Rect,
    /// The part to draw in image pixels, or `None` for all of it.
    pub src: Option<Rect>,
    /// The filter.
    pub sampling: Sampling,
}

impl ImageDraw {
    /// What the size to decode depends on besides that of the image: the size
    /// of all of it, or else the scale. Not where it is, although boxes are
    /// rounded to whole pixels there: other places of the same image would
    /// change with it.
    fn asks(&self, ts: &Affine) -> [f32; 4] {
        let size = match self.src {
            None => [self.dest.width, self.dest.height, 0.0, 0.0],
            Some(s) => [0.0, 0.0, self.dest.width / s.width, self.dest.height / s.height],
        };
        let ((w, h), (x, y)) = (ts.stretch((size[0], size[1])), ts.stretch((size[2], size[3])));
        [w, h, x, y]
    }

    /// The size to decode for an image of size `size`, in device pixels.
    pub(crate) fn need(&self, ts: &Affine, (w, h): (u32, u32)) -> (f32, f32) {
        let (width, height) = (w as f32, h as f32);
        match (self.sampling, self.src) {
            (Sampling::Pixelated, _) => (width, height),
            (_, None) => {
                let [w, h, ..] = self.asks(ts);
                (w.round(), h.round())
            }
            _ => {
                let [.., x, y] = self.asks(ts);
                (width * x, height * y)
            }
        }
    }
}

/// A gradient colour stop.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct GradientStop {
    /// Position along the gradient line; 0 is the start and 1 the end.
    pub offset: f32,
    /// Colour at that position.
    pub color: Color,
}

/// A linear gradient that fills `rect`.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct LinearGradient {
    /// The filled box.
    pub rect: Rect,
    /// Start of the gradient line.
    pub start: Point,
    /// End of the gradient line.
    pub end: Point,
    pub(crate) stop_start: u32,
    pub(crate) stop_len: u32,
}

/// The geometry of a gradient.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum GradientKind {
    /// Along a line. [`linear_gradient_line`] has the CSS angle rules.
    Linear {
        /// Where offset 0 is.
        start: Point,
        /// Where offset 1 is.
        end: Point,
    },
    /// Outwards from a point. [`radial_gradient_radii`] has the CSS size rules.
    Radial {
        /// Where offset 0 is.
        center: Point,
        /// Horizontal and vertical distance of offset 1.
        radii: (f32, f32),
    },
    /// Clockwise around a point; offset 1 is a full turn.
    Conic {
        /// The centre.
        center: Point,
        /// Where offset 0 is; 0 points up and 90 to the right.
        from_degrees: f32,
    },
}

/// A gradient of any kind, optionally repeating and tiled.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Gradient {
    /// The painted area.
    pub area: Rect,
    /// The geometry, in the coordinates of `area` and `tile`.
    pub kind: GradientKind,
    /// Repeats the range between the first and last stop endlessly.
    pub repeating: bool,
    /// The box to repeat, or `None` to fill `area` once.
    pub tile: Option<Tiling>,
    pub(crate) stop_start: u32,
    pub(crate) stop_len: u32,
}

/// One background tile and how it repeats.
///
/// [`background_tiling`] computes it from the CSS background properties.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Tiling {
    /// Position and size of one tile.
    pub tile: Rect,
    /// Repeats the tile left and right.
    pub repeat_x: bool,
    /// Repeats the tile up and down.
    pub repeat_y: bool,
    /// Gaps between tiles.
    pub spacing: Point,
}

/// An image painted as background tiles.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct TiledImage {
    /// The image; each tile shows all of it, or a part.
    pub image: ImageId,
    /// The part in image pixels.
    pub src: Option<Rect>,
    /// The painted area; tiles are cut off at its edges.
    pub area: Rect,
    /// The tiles.
    pub tiling: Tiling,
    /// The filter.
    pub sampling: Sampling,
}

/// What a mask is made of.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum MaskImage<'a> {
    /// An image; each tile shows all of it.
    Image(ImageId, Sampling),
    /// A gradient, given for the tile at [`Tiling::tile`].
    Gradient {
        /// The geometry.
        kind: GradientKind,
        /// Repeats the range between the first and last stop endlessly.
        repeating: bool,
        /// The colour stops.
        stops: &'a [GradientStop],
    },
}

/// Which property of a mask image decides how much stays visible.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum MaskMode {
    /// Its alpha (CSS `mask-mode: alpha`, and `match-source` for all images).
    #[default]
    Alpha,
    /// Its brightness times its alpha (CSS `mask-mode: luminance`).
    Luminance,
}

/// How a mask layer is combined with those below it (CSS `mask-composite`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum MaskComposite {
    /// Both count.
    #[default]
    Add,
    /// Only where the layers below are not.
    Subtract,
    /// Only where the layers below are, too.
    Intersect,
    /// Where one of them is, but not both.
    Exclude,
}

/// One layer of a mask.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct MaskLayer<'a> {
    /// The image or gradient.
    pub image: MaskImage<'a>,
    /// Where the layer is painted (CSS `mask-clip`); it is empty elsewhere.
    pub area: Rect,
    /// Position, size and repetition; see [`background_tiling`].
    pub tiling: Tiling,
    /// How it is read.
    pub mode: MaskMode,
    /// How it is combined with the layers after it in the list. The last one
    /// has nothing to be combined with.
    pub composite: MaskComposite,
}

/// A recorded mask layer.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct MaskPart {
    /// A [`Command::TiledImage`] or [`Command::Gradient`] that draws it.
    pub content: Command,
    /// How the result is read.
    pub mode: MaskMode,
    /// How it is combined with the parts after it.
    pub composite: MaskComposite,
}

/// A CSS `background-repeat` keyword for one axis.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum BackgroundRepeat {
    /// `repeat`: tiles touch and are cut off at the edges.
    #[default]
    Repeat,
    /// `no-repeat`: one tile.
    NoRepeat,
    /// `space`: whole tiles with equal gaps.
    Space,
    /// `round`: the tile size changes so that whole tiles fit.
    Round,
}

/// An outer box shadow. It is not drawn under the box itself.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct BoxShadow {
    /// The border box that casts the shadow.
    pub rect: Rect,
    /// The corner radii of that box.
    pub radii: CornerRadii,
    /// Shadow offset.
    pub offset: Point,
    /// CSS blur radius; the Gaussian's standard deviation is half of it.
    pub blur: f32,
    /// How far the shadow grows beyond the box.
    pub spread: f32,
    /// Shadow colour.
    pub color: Color,
}

/// A recorded page or fragment, in CSS pixels with y pointing down.
///
/// Pushes and pops should balance. Extra pops are ignored, and open groups
/// are closed at the end of the list.
#[derive(Clone, Debug, Default)]
pub struct DisplayList {
    pub(crate) print: Option<Box<crate::pdf::Sources>>,
    stream: Stream,
    pub(crate) palette_layers: usize,
    /// Something was put into a group.
    groups: bool,
    text_styles: PageVec<TextStyle>,
    known_styles: KnownStyles,
    /// For the runs that are added next.
    stroke: f32,
    border_styles: PageVec<BorderStyle>,
    radii: PageVec<CornerRadii>,
    images: PageVec<ImageDraw>,
    gradients: PageVec<LinearGradient>,
    stops: PageVec<GradientStop>,
    shadows: PageVec<BoxShadow>,
    transforms: PageVec<Affine>,
    inset_shadows: PageVec<BoxShadow>,
    any_gradients: PageVec<Gradient>,
    tiled_images: PageVec<TiledImage>,
    /// Ranges in `mask_parts`.
    masks: PageVec<(u32, u32)>,
    mask_parts: PageVec<MaskPart>,
    backdrops: PageVec<Backdrop>,
    /// Ranges in `filter_steps`.
    filters: PageVec<(u32, u32)>,
    filter_steps: PageVec<Filter>,
    clip_paths: Vec<Arc<ClipPath>>,
    nested: Vec<NestedList>,
    /// A nested list has backdrops.
    nested_backdrops: bool,
    /// Made by the accessors that need it.
    unpacked: OnceLock<Box<Unpacked>>,
}

/// The commands with everything they refer to in tables.
#[derive(Clone, Debug, Default)]
struct Unpacked {
    commands: Vec<Command>,
    rounded: Vec<RoundedRect>,
    borders: Vec<Border>,
    texts: Vec<TextRun>,
    glyphs: Vec<PositionedGlyph>,
}

/// Outlines of letters are not wider, in CSS pixels.
const MAX_STROKE: f32 = 10_000.0;

/// Appends and returns the index.
fn push<T: Copy>(vec: &mut PageVec<T>, item: T) -> u32 {
    vec.push(item);
    (vec.len() - 1) as u32
}

impl DisplayList {
    /// Creates an empty list.
    pub fn new() -> Self {
        Self::default()
    }

    /// Fills a rectangle.
    pub fn fill_rect(&mut self, rect: Rect, color: Color) {
        self.stream_mut().fill(&rect, color);
    }

    /// Fills a rounded rectangle; becomes a plain one if no corner is rounded.
    pub fn fill_rounded_rect(&mut self, rect: Rect, radii: CornerRadii, color: Color) {
        if radii.is_zero() {
            return self.fill_rect(rect, color);
        }
        let i = intern(&mut self.radii, &radii);
        self.stream_mut().round(&rect, i, color);
    }

    /// Draws a border.
    pub fn border(&mut self, border: Border) {
        let Border { rect, radii, sides } = border;
        let i = intern_border(&mut self.border_styles, &BorderStyle { radii, sides });
        self.stream_mut().border(&rect, i);
    }

    /// Draws a shaped run with its baseline starting at `origin`.
    ///
    /// Move `origin.x` by [`ShapedRun::advance`] for the next run on the line.
    /// Glyphs of an [upright](ShapedRun::upright) run go down from `origin`,
    /// which is on the baseline of letters that lie on their side; the next one
    /// starts at `origin.y` plus the advance. They get no decoration.
    pub fn shaped_run(
        &mut self,
        run: &ShapedRun,
        origin: Point,
        color: Color,
        decoration: Option<Decoration>,
    ) {
        let mut pen = 0.0;
        if run.upright {
            let glyphs = run.glyphs.iter().map(|g| {
                let y = pen + g.y_offset;
                pen += g.x_advance;
                PositionedGlyph {
                    x: g.x_offset / run.stretch,
                    y,
                    id: g.id,
                }
            });
            let narrow = run.stretch != 1.0;
            if narrow {
                let m = Affine::new(run.stretch, 0.0, 0.0, 1.0, origin.x, 0.0);
                self.push_transform(m);
            }
            let at = Point::new(if narrow { 0.0 } else { origin.x }, origin.y);
            self.text_run(run.font_id, run.size_px, color, at, 0.0, glyphs, None);
            if narrow {
                self.pop_transform();
            }
            return;
        }
        let glyphs = run.glyphs.iter().map(|g| {
            let out = PositionedGlyph {
                x: pen + g.x_offset,
                y: g.y_offset,
                id: g.id,
            };
            pen += g.x_advance;
            out
        });
        self.text_run(
            run.font_id,
            run.size_px,
            color,
            origin,
            run.advance,
            glyphs,
            decoration,
        );
    }

    /// Draws glyphs that the caller has positioned. `width` is the length of
    /// the decoration lines.
    #[allow(clippy::too_many_arguments)]
    pub fn text_run(
        &mut self,
        font: FontId,
        size: f32,
        color: Color,
        origin: Point,
        width: f32,
        glyphs: impl IntoIterator<Item = PositionedGlyph>,
        decoration: Option<Decoration>,
    ) {
        let style = TextStyle {
            font,
            size,
            color,
            stroke: self.stroke,
            decoration,
        };
        let run = NewRun {
            style: self.known_styles.intern(&mut self.text_styles, &style),
            origin,
            width,
        };
        if let Some(print) = &mut self.print {
            print.finish_run(self.stream.len());
        }
        self.stream_mut().text(&run, style.reach(), glyphs);
    }

    /// Lets the text that is added from now on consist of the outlines of its
    /// glyphs, `width` CSS pixels wide with half of that inside. 0 is usual
    /// text.
    pub fn set_text_stroke(&mut self, width: f32) {
        self.stroke = if width > 0.0 { width.min(MAX_STROKE) } else { 0.0 };
    }

    /// Draws an image, or the part `src` of it, scaled to `dest`.
    pub fn image(&mut self, image: ImageId, dest: Rect, src: Option<Rect>, sampling: Sampling) {
        let i = push(
            &mut self.images,
            ImageDraw {
                image,
                dest,
                src,
                sampling,
            },
        );
        self.drawing(Command::Image(i));
    }

    /// Fills `rect` with a gradient from `start` to `end`. See
    /// [`linear_gradient_line`] for the CSS angle rules.
    pub fn linear_gradient(
        &mut self,
        rect: Rect,
        start: Point,
        end: Point,
        stops: &[GradientStop],
    ) {
        let (stop_start, stop_len) = self.push_stops(stops);
        let i = push(
            &mut self.gradients,
            LinearGradient {
                rect,
                start,
                end,
                stop_start,
                stop_len,
            },
        );
        self.drawing(Command::LinearGradient(i));
    }

    fn push_stops(&mut self, stops: &[GradientStop]) -> (u32, u32) {
        let start = self.stops.len() as u32;
        for s in stops {
            push(&mut self.stops, *s);
        }
        (start, stops.len() as u32)
    }

    /// Fills `area` with a gradient of any kind. With `repeating`, the stops
    /// repeat endlessly in both directions.
    pub fn gradient(
        &mut self,
        area: Rect,
        kind: GradientKind,
        repeating: bool,
        stops: &[GradientStop],
    ) {
        let i = self.push_gradient(area, kind, repeating, None, stops);
        self.drawing(Command::Gradient(i));
    }

    /// Fills `area` with tiles that each show a gradient. The points in `kind`
    /// are given for the tile at `tiling.tile`.
    pub fn tiled_gradient(
        &mut self,
        area: Rect,
        tiling: Tiling,
        kind: GradientKind,
        repeating: bool,
        stops: &[GradientStop],
    ) {
        let i = self.push_gradient(area, kind, repeating, Some(tiling), stops);
        self.drawing(Command::Gradient(i));
    }

    fn push_gradient(
        &mut self,
        area: Rect,
        kind: GradientKind,
        repeating: bool,
        tile: Option<Tiling>,
        stops: &[GradientStop],
    ) -> u32 {
        let (stop_start, stop_len) = self.push_stops(stops);
        push(
            &mut self.any_gradients,
            Gradient {
                area,
                kind,
                repeating,
                tile,
                stop_start,
                stop_len,
            },
        )
    }

    /// Fills `area` with copies of an image.
    pub fn tiled_image(&mut self, image: ImageId, area: Rect, tiling: Tiling, sampling: Sampling) {
        self.tiled_part(image, None, area, tiling, sampling);
    }

    /// The same with only a part of the image on each tile, given in image
    /// pixels. None if the part is empty.
    pub fn tiled_part(
        &mut self,
        image: ImageId,
        src: Option<Rect>,
        area: Rect,
        tiling: Tiling,
        sampling: Sampling,
    ) {
        let i = push(
            &mut self.tiled_images,
            TiledImage {
                image,
                src,
                area,
                tiling,
                sampling,
            },
        );
        self.drawing(Command::TiledImage(i));
    }

    /// Draws an inset box shadow. `rect` and `radii` are the padding box and
    /// its corners; the shadow falls inwards from its edges, `spread` grows it
    /// inwards and `offset` moves it.
    pub fn inset_box_shadow(&mut self, shadow: BoxShadow) {
        let i = push(&mut self.inset_shadows, shadow);
        self.drawing(Command::InsetShadow(i));
    }

    /// Draws an outer box shadow.
    pub fn box_shadow(&mut self, shadow: BoxShadow) {
        let i = push(&mut self.shadows, shadow);
        self.drawing(Command::BoxShadow(i));
    }

    /// Clips to a rectangle until [`pop_clip`](Self::pop_clip).
    pub fn push_clip_rect(&mut self, rect: Rect) {
        self.stream_mut().clip(&rect);
    }

    /// Clips to a rounded rectangle until [`pop_clip`](Self::pop_clip).
    pub fn push_clip_rounded_rect(&mut self, rect: Rect, radii: CornerRadii) {
        if radii.is_zero() {
            return self.push_clip_rect(rect);
        }
        let i = intern(&mut self.radii, &radii);
        self.stream_mut().round_clip(&rect, i);
    }

    /// Clips to a shape until [`pop_clip`](Self::pop_clip), with smooth edges.
    /// It costs one mask with a few numbers per row, and no group. For an
    /// element with a `clip-path`, push it outside of all that the element
    /// and its children paint.
    pub fn push_clip_path(&mut self, path: impl Into<Arc<ClipPath>>) {
        self.clip_paths.push(path.into());
        let i = self.clip_paths.len() as u32 - 1;
        self.stream_mut().plain(Command::PushClipPath(i));
    }

    /// Undoes the last clip.
    pub fn pop_clip(&mut self) {
        self.stream_mut().plain(Command::PopClip);
    }

    /// Starts a group with this opacity until [`pop_layer`](Self::pop_layer).
    pub fn push_opacity(&mut self, opacity: f32) {
        // Opaque ones, and those with a wrong value, need no surface.
        self.groups |= opacity < 1.0;
        self.stream_mut().plain(Command::PushOpacity(opacity));
    }

    /// Shows what follows, until [`pop_mask`](Self::pop_mask), only as far as
    /// a mask allows. The mask is placed and tiled like a background; where it
    /// paints nothing, or if its image is missing, nothing shows.
    ///
    /// `area` is the CSS `mask-clip` box. For an element with a mask, push it
    /// outside of the element's own backgrounds, borders and children.
    pub fn push_mask(&mut self, image: MaskImage, area: Rect, tiling: Tiling, mode: MaskMode) {
        self.push_mask_layers(&[MaskLayer {
            image,
            area,
            tiling,
            mode,
            composite: MaskComposite::Add,
        }]);
    }

    /// Like [`push_mask`](Self::push_mask) with several layers, the topmost
    /// first as in CSS. No layers hide everything.
    pub fn push_mask_layers(&mut self, layers: &[MaskLayer]) {
        let start = self.mask_parts.len() as u32;
        for l in layers {
            let content = match l.image {
                MaskImage::Image(image, sampling) => Command::TiledImage(push(
                    &mut self.tiled_images,
                    TiledImage {
                        image,
                        src: None,
                        area: l.area,
                        tiling: l.tiling,
                        sampling,
                    },
                )),
                MaskImage::Gradient {
                    kind,
                    repeating,
                    stops,
                } => Command::Gradient(self.push_gradient(
                    l.area,
                    kind,
                    repeating,
                    Some(l.tiling),
                    stops,
                )),
            };
            push(
                &mut self.mask_parts,
                MaskPart {
                    content,
                    mode: l.mode,
                    composite: l.composite,
                },
            );
        }
        let i = push(&mut self.masks, (start, layers.len() as u32));
        self.groups = true;
        self.stream_mut().plain(Command::PushMask(i));
    }

    /// Ends the last mask. The same as [`pop_layer`](Self::pop_layer).
    pub fn pop_mask(&mut self) {
        self.pop_layer();
    }

    fn add_filters(&mut self, filters: &[Filter]) -> u32 {
        let start = self.filter_steps.len() as u32;
        for f in filters {
            push(&mut self.filter_steps, *f);
        }
        push(&mut self.filters, (start, filters.len() as u32))
    }

    /// Puts what follows, until [`pop_layer`](Self::pop_layer), through some
    /// filters, the first one first.
    pub fn push_filter(&mut self, filters: &[Filter]) {
        let i = self.add_filters(filters);
        self.groups = true;
        self.stream_mut().plain(Command::PushFilter(i));
    }

    /// Mixes what follows, until [`pop_layer`](Self::pop_layer), with what is
    /// below. With [`BlendMode::Normal`] it is painted as usual, but blending
    /// inside of it does not see anything below (CSS `isolation: isolate`).
    pub fn push_blend(&mut self, mode: BlendMode) {
        self.groups = true;
        self.stream_mut().plain(Command::PushBlend(mode));
    }

    /// Filters what is painted so far inside of a box. With an `opacity`
    /// below 1 the original shows through.
    pub fn backdrop(&mut self, rect: Rect, radii: CornerRadii, opacity: f32, filters: &[Filter]) {
        self.group_backdrop(rect, radii, opacity, filters, 0);
    }

    /// Draws the backdrop as the first content of a box, sampling below
    /// its own groups so that its mask and opacity apply to the result too.
    pub fn group_backdrop(
        &mut self,
        rect: Rect,
        radii: CornerRadii,
        opacity: f32,
        filters: &[Filter],
        groups: u8,
    ) {
        let backdrop = Backdrop {
            groups,
            shape: RoundedRect { rect, radii },
            opacity,
            filters: self.add_filters(filters),
        };
        let i = push(&mut self.backdrops, backdrop);
        self.stream_mut().plain(Command::Backdrop(i));
    }

    /// Ends the last group: opacity, mask, filter or blending.
    pub fn pop_layer(&mut self) {
        self.stream_mut().plain(Command::PopLayer);
    }

    /// Applies a transform until [`pop_transform`](Self::pop_transform). It
    /// maps the coordinates of the enclosed commands to the current ones.
    pub fn push_transform(&mut self, transform: Affine) {
        let i = push(&mut self.transforms, transform);
        self.stream_mut().plain(Command::PushTransform(i));
    }

    /// Undoes the last transform.
    pub fn pop_transform(&mut self) {
        self.stream_mut().plain(Command::PopTransform);
    }

    /// Adds a drawing command that is only a number.
    fn drawing(&mut self, command: Command) {
        let area = self.bounds(&command).unwrap_or_default();
        let image = matches!(command, Command::Image(_) | Command::TiledImage(_));
        self.stream_mut().plain(command);
        self.stream.drew(&area, image);
    }

    /// The stream, for adding a command.
    #[inline]
    pub(crate) fn stream_mut(&mut self) -> &mut Stream {
        if self.unpacked.get().is_some() {
            self.unpacked = OnceLock::new();
        }
        &mut self.stream
    }

    /// Drops the first `count` commands, for example the background of the
    /// canvas. What they refer to stays in the side tables.
    pub fn skip_commands(&mut self, count: usize) {
        self.stream_mut().skip(count);
    }

    /// The commands as painting wants them: the numbers of text runs, borders
    /// and rounded boxes are for [`text_at`](Self::text_at),
    /// [`border_at`](Self::border_at) and [`rounded_at`](Self::rounded_at).
    pub(crate) fn packed(&self) -> Commands<'_> {
        self.stream.commands()
    }

    /// Like [`packed`](Self::packed), from a place on.
    pub(crate) fn packed_at(&self, place: u32) -> Commands<'_> {
        self.stream.commands_at(place)
    }

    /// Parts of the list that can be skipped, from a place on.
    pub(crate) fn chunks_from(&self, place: u32) -> &[Chunk] {
        self.stream.chunks_from(place)
    }

    /// Whether there are groups: opacity, masks, filters or blending.
    pub(crate) fn has_groups(&self) -> bool {
        self.groups
    }

    #[inline]
    pub(crate) fn text_at(&self, place: u32) -> Option<(TextRun, Glyphs<'_>)> {
        let (head, glyphs) = self.stream.run(place);
        let style = self.text_styles.get(head.style as usize)?;
        let count = glyphs.size_hint().0 as u32;
        Some((TextRun::join(&head, style, place, count), glyphs))
    }

    #[inline]
    pub(crate) fn border_at(&self, place: u32) -> Option<Border> {
        let (rect, i) = self.stream.rect_and_index(place);
        let BorderStyle { radii, sides } = *self.border_styles.get(i)?;
        Some(Border { rect, radii, sides })
    }

    #[inline]
    pub(crate) fn rounded_at(&self, place: u32) -> Option<RoundedRect> {
        let (rect, i) = self.stream.rect_and_index(place);
        let radii = *self.radii.get(i)?;
        Some(RoundedRect { rect, radii })
    }

    fn unpacked(&self) -> &Unpacked {
        self.unpacked.get_or_init(|| {
            let mut out = Unpacked::default();
            for command in self.packed() {
                let command = match command {
                    Command::TextRun(at) => {
                        let Some((mut run, glyphs)) = self.text_at(at) else {
                            continue;
                        };
                        run.glyph_start = out.glyphs.len() as u32;
                        out.glyphs.extend(glyphs);
                        out.texts.push(run);
                        Command::TextRun(out.texts.len() as u32 - 1)
                    }
                    Command::Border(at) => {
                        out.borders.extend(self.border_at(at));
                        Command::Border(out.borders.len() as u32 - 1)
                    }
                    Command::FillRoundedRect(at, color) => {
                        out.rounded.extend(self.rounded_at(at));
                        Command::FillRoundedRect(out.rounded.len() as u32 - 1, color)
                    }
                    Command::PushClipRoundedRect(at) => {
                        out.rounded.extend(self.rounded_at(at));
                        Command::PushClipRoundedRect(out.rounded.len() as u32 - 1)
                    }
                    other => other,
                };
                out.commands.push(command);
            }
            Box::new(out)
        })
    }

    /// The commands in paint order.
    pub fn commands(&self) -> &[Command] {
        &self.unpacked().commands
    }

    /// True if nothing was recorded.
    pub fn is_empty(&self) -> bool {
        self.stream.is_empty()
    }

    /// Side table for rounded fills and clips.
    pub fn rounded_rects(&self) -> &[RoundedRect] {
        &self.unpacked().rounded
    }

    /// Side table for borders.
    pub fn borders(&self) -> &[Border] {
        &self.unpacked().borders
    }

    /// Side table for text runs.
    pub fn text_runs(&self) -> &[TextRun] {
        &self.unpacked().texts
    }

    /// The glyphs of a run from [`text_runs`](Self::text_runs).
    pub fn glyphs(&self, run: &TextRun) -> &[PositionedGlyph] {
        let start = run.glyph_start as usize;
        self.unpacked()
            .glyphs
            .get(start..start + run.glyph_len as usize)
            .unwrap_or_default()
    }

    /// The decoration of a run, if it has one.
    pub fn decoration(&self, run: &TextRun) -> Option<&Decoration> {
        let style = self.text_styles.get(run.decoration as usize)?;
        style.decoration.as_ref()
    }

    /// The fonts of the text, each at least once.
    pub(crate) fn fonts(&self) -> impl Iterator<Item = FontId> + '_ {
        self.text_styles.iter().map(|s| s.font)
    }

    /// Side table for images.
    pub fn images(&self) -> &[ImageDraw] {
        &self.images
    }

    /// Side table for gradients.
    pub fn gradients(&self) -> &[LinearGradient] {
        &self.gradients
    }

    /// The stops of a gradient from [`gradients`](Self::gradients).
    pub fn stops(&self, gradient: &LinearGradient) -> &[GradientStop] {
        self.stop_range(gradient.stop_start, gradient.stop_len)
    }

    fn stop_range(&self, start: u32, len: u32) -> &[GradientStop] {
        let start = start as usize;
        self.stops
            .get(start..start + len as usize)
            .unwrap_or_default()
    }

    /// Side table for [`Command::Gradient`].
    pub fn any_gradients(&self) -> &[Gradient] {
        &self.any_gradients
    }

    /// The stops of a gradient from [`any_gradients`](Self::any_gradients).
    pub fn gradient_stops(&self, gradient: &Gradient) -> &[GradientStop] {
        self.stop_range(gradient.stop_start, gradient.stop_len)
    }

    /// Side table for tiled images.
    pub fn tiled_images(&self) -> &[TiledImage] {
        &self.tiled_images
    }

    /// The layers of mask `mask`, for [`Command::PushMask`].
    pub fn mask_parts(&self, mask: u32) -> &[MaskPart] {
        let (start, len) = self.masks.get(mask as usize).copied().unwrap_or_default();
        self.mask_parts
            .get(start as usize..(start + len) as usize)
            .unwrap_or_default()
    }

    /// The filters numbered `filters`.
    pub fn filters(&self, filters: u32) -> &[Filter] {
        let (start, len) = self
            .filters
            .get(filters as usize)
            .copied()
            .unwrap_or_default();
        self.filter_steps
            .get(start as usize..(start + len) as usize)
            .unwrap_or_default()
    }

    /// Side table for [`Command::PushClipPath`].
    pub fn clip_paths(&self) -> &[Arc<ClipPath>] {
        &self.clip_paths
    }

    /// Side table for [`Command::List`].
    pub fn nested_lists(&self) -> &[NestedList] {
        &self.nested
    }

    pub(crate) fn add_nested(&mut self, nested: NestedList) -> u32 {
        self.groups |= nested.list.groups;
        self.nested_backdrops |= nested.list.has_backdrops();
        self.nested.push(nested);
        self.nested.len() as u32 - 1
    }

    /// Whether anything is filtered that was painted before, here or in a
    /// nested list.
    pub(crate) fn has_backdrops(&self) -> bool {
        !self.backdrops.is_empty() || self.nested_backdrops
    }

    /// Side table for [`Command::Backdrop`].
    pub fn backdrops(&self) -> &[Backdrop] {
        &self.backdrops
    }

    /// How far a pixel can matter to others through filters, in CSS pixels.
    /// The filters of nested lists count if they take what is below a box.
    pub(crate) fn filter_reach(&self) -> f32 {
        self.reach_of_filters(0)
    }

    fn reach_of_filters(&self, depth: usize) -> f32 {
        let nested = self.nested.iter().filter(|n| depth < MAX_NESTED && n.list.has_backdrops());
        let nested: f32 = nested.map(|n| n.list.reach_of_filters(depth + 1)).sum();
        if self.filter_steps.is_empty() && nested == 0.0 {
            return 0.0;
        }
        // Filters may be nested, and so may the transforms around them.
        let (mut ts, mut stack, mut scale) = (Affine::IDENTITY, Vec::new(), 1.0f32);
        if !self.transforms.is_empty() {
            for command in self.packed() {
                self.follow(&command, &mut ts, &mut stack);
                if matches!(command, Command::PushFilter(_) | Command::Backdrop(_) | Command::List(_)) {
                    scale = scale.max(ts.reach());
                }
            }
        }
        (self.filter_steps.iter().map(Filter::reach).sum::<f32>() + nested) * scale
    }

    /// Side table for inset shadows.
    pub fn inset_shadows(&self) -> &[BoxShadow] {
        &self.inset_shadows
    }

    /// Side table for shadows.
    pub fn shadows(&self) -> &[BoxShadow] {
        &self.shadows
    }

    /// Side table for transforms.
    pub fn transforms(&self) -> &[Affine] {
        &self.transforms
    }

    /// Releases spare capacity. Call it once the list is complete. By then all
    /// clips, groups and transforms are closed, each inside of the one around
    /// it. Other lists are painted as well, but any change in them is one of
    /// the whole picture; see [`changed_area`](Self::changed_area).
    pub fn shrink_to_fit(&mut self) {
        debug_assert!(
            {
                let mut nesting = Nesting::default();
                self.packed().for_each(|c| nesting.see(&c));
                nesting.is_whole()
            },
            "clips, groups or transforms cross"
        );
        self.stream_mut().shrink_to_fit();
        self.text_styles.shrink_to_fit();
        self.border_styles.shrink_to_fit();
        self.radii.shrink_to_fit();
        self.images.shrink_to_fit();
        self.gradients.shrink_to_fit();
        self.stops.shrink_to_fit();
        self.shadows.shrink_to_fit();
        self.transforms.shrink_to_fit();
        self.inset_shadows.shrink_to_fit();
        self.any_gradients.shrink_to_fit();
        self.tiled_images.shrink_to_fit();
        self.masks.shrink_to_fit();
        self.mask_parts.shrink_to_fit();
        self.backdrops.shrink_to_fit();
        self.filters.shrink_to_fit();
        self.filter_steps.shrink_to_fit();
        self.clip_paths.shrink_to_fit();
        self.nested.shrink_to_fit();
    }

    /// Bytes held by the list, without those of nested lists.
    pub fn memory_usage(&self) -> usize {
        let unpacked = self.unpacked.get().map_or(0, |u| {
            size_of_val(&*u.commands)
                + size_of_val(&*u.rounded)
                + size_of_val(&*u.borders)
                + size_of_val(&*u.texts)
                + size_of_val(&*u.glyphs)
        });
        unpacked
            + self.stream.memory()
            + self.text_styles.bytes()
            + self.border_styles.bytes()
            + self.radii.bytes()
            + self.images.bytes()
            + self.gradients.bytes()
            + self.stops.bytes()
            + self.shadows.bytes()
            + self.transforms.bytes()
            + self.inset_shadows.bytes()
            + self.any_gradients.bytes()
            + self.tiled_images.bytes()
            + self.masks.bytes()
            + self.mask_parts.bytes()
            + self.backdrops.bytes()
            + self.filters.bytes()
            + self.filter_steps.bytes()
            + self.clip_paths.capacity() * size_of::<Arc<ClipPath>>()
            + self.nested.capacity() * size_of::<NestedList>()
            + self.clip_paths.iter().map(|p| p.memory()).sum::<usize>()
    }

    /// The area in which this list and `other` may paint different pixels, or
    /// `None` if they paint the same. Everything counts as changed if clips,
    /// groups or transforms of a list cross each other or stay open.
    ///
    /// Compares the commands at the start and at the end and takes the bounds
    /// of what is left in between, so it needs one pass over both lists. If
    /// that is only a part of a clip, a group or a transform, all of it counts.
    /// Nested lists in the same place are compared in the same way, and only
    /// what differs in them counts.
    ///
    /// An image that is drawn more than once has one decoded size for all of
    /// them, so all places count if the largest of them is another one.
    pub fn changed_area(&self, other: &Self) -> Option<Rect> {
        let reach = self.filter_reach().max(other.filter_reach());
        let (area, images) = self.changed_commands(other, reach)?;
        Some(match images.then(|| self.changed_images(other)).flatten() {
            Some(images) => around(Some(area), images.inflate(reach)),
            None => area,
        })
    }

    /// Where the list may paint: a rectangle for each command that draws, in the
    /// coordinates of the list, cut by the clips around it.
    pub fn drawn_areas(&self) -> Vec<Rect> {
        let reach = self.filter_reach();
        let (mut ts, mut stack) = (Affine::IDENTITY, Vec::new());
        let mut clips: Vec<Option<Rect>> = Vec::new();
        let mut out = Vec::new();
        let cut = |r: Rect, by: &Rect| {
            Rect::from_edges(r.x.max(by.x), r.y.max(by.y), r.right().min(by.right()), r.bottom().min(by.bottom()))
        };
        for command in self.packed() {
            let clip = match command {
                Command::PushClipRect(r) => Some(Some(r)),
                Command::PushClipRoundedRect(at) => Some(Some(self.stream.rect(at))),
                Command::PushClipPath(_) => Some(None),
                _ => None,
            };
            let around = clips.last().copied().flatten();
            if let Some(clip) = clip {
                let clip = clip.map(|r| ts.map_rect(&r));
                clips.push(match (clip, around) {
                    (Some(r), Some(by)) => Some(cut(r, &by)),
                    (one, other) => one.or(other),
                });
            } else if let Command::PopClip = command {
                clips.pop();
            } else if let Some(r) = self.bounds(&command) {
                // What a filter spreads is cut by the clips around the filter only,
                // so there the clip counts with that much more.
                let r = ts.map_rect(&r).inflate(reach);
                let r = around.map_or(r, |by| cut(r, &by.inflate(reach)));
                if !r.is_empty() && (r.x + r.y + r.width + r.height).is_finite() {
                    out.push(r);
                }
            }
            self.follow(&command, &mut ts, &mut stack);
        }
        out
    }

    /// Which of some rectangles this list and `other` may paint differently.
    ///
    /// Finer than [`changed_area`](Self::changed_area) if things far from each
    /// other have changed: what is painted in a part depends on the commands
    /// that reach it and their order, so only those are compared.
    pub fn changed_parts(&self, other: &Self, parts: &[Rect]) -> Vec<bool> {
        let Some(area) = self.changed_area(other) else {
            return vec![false; parts.len()];
        };
        let mut out: Vec<bool> = parts.iter().map(|p| meets(p, &area)).collect();
        let open: Vec<usize> = (0..parts.len()).filter(|i| out[*i]).collect();
        if !(2..=64).contains(&open.len()) {
            return out;
        }
        let reach = self.filter_reach().max(other.filter_reach());
        let near: Vec<Rect> = open.iter().map(|i| parts[*i].inflate(reach)).collect();
        let images = self.changed_images(other);
        let (Some(a), Some(b)) = (self.commands_in(&near), other.commands_in(&near)) else {
            return out;
        };
        for ((i, near), (a, b)) in open.into_iter().zip(&near).zip(a.iter().zip(&b)) {
            let same = |((x, s), (y, t)): (&(Command, Affine), &(Command, Affine))| {
                let (Command::List(i), Command::List(j)) = (x, y) else {
                    return self.same_command(x, other, y);
                };
                let pair = self.nested.get(*i as usize).zip(other.nested.get(*j as usize));
                // Transforms are commands, too, so that both are in one place.
                s == t
                    && pair.is_some_and(|(k, l)| {
                        k.same_place(l) && k.changed_area(l).is_none_or(|r| !meets(&s.map_rect(&r), near))
                    })
            };
            out[i] = images.is_some_and(|r| meets(&r, near)) || a.len() != b.len() || !a.iter().zip(b).all(same);
        }
        out
    }

    /// For each part the commands that reach it, with the transform they are
    /// in, and the ranges around them. `None` if the list is wrong. There can
    /// be up to 64 parts.
    fn commands_in(&self, parts: &[Rect]) -> Option<Vec<Vec<(Command, Affine)>>> {
        let mut out = vec![Vec::new(); parts.len()];
        let add = |out: &mut Vec<Vec<_>>, to: u64, c: (Command, Affine)| {
            out.iter_mut().enumerate().filter(|(i, _)| to >> i & 1 == 1).for_each(|(_, v)| v.push(c));
        };
        // Open ranges, and the parts that have them already: those in which
        // nothing is painted do not count.
        let mut open: Vec<(Command, Affine, u64)> = Vec::new();
        let mut nesting = Nesting::default();
        let (mut ts, mut stack) = (Affine::IDENTITY, Vec::new());
        for command in self.packed() {
            nesting.see(&command);
            match command.nesting() {
                1 => open.push((command, ts, 0)),
                -1 => add(&mut out, open.pop()?.2, (command, Affine::IDENTITY)),
                _ => {
                    let bounds = self.bounds(&command).map(|b| ts.map_rect(&b));
                    let known = bounds.filter(|b| (b.x + b.y + b.width + b.height).is_finite());
                    let touches = |p: &Rect| known.is_none_or(|b| meets(&b, p));
                    let to = parts.iter().enumerate().fold(0, |m, (i, p)| m | u64::from(touches(p)) << i);
                    for (c, t, has) in &mut open {
                        add(&mut out, to & !*has, (*c, *t));
                        *has |= to;
                    }
                    add(&mut out, to, (command, ts));
                }
            }
            self.follow(&command, &mut ts, &mut stack);
        }
        nesting.is_whole().then_some(out)
    }

    /// Where images are that both lists draw, but need at another size.
    fn changed_images(&self, other: &Self) -> Option<Rect> {
        if !self.repeats_images() && !other.repeats_images() {
            return None;
        }
        let (a, b) = (self.image_uses(), other.image_uses());
        let changed = a.iter().filter_map(|(id, x)| b.get(id).filter(|y| x.0 != y.0).map(|y| around(Some(x.1), y.1)));
        changed.fold(None, |all, r| Some(around(all, r)))
    }

    fn repeats_images(&self) -> bool {
        let images = self.images.iter().map(|d| d.image).chain(self.tiled_images.iter().map(|d| d.image));
        let mut ids: Vec<u32> = images.map(|i| i.0).collect();
        ids.sort_unstable();
        ids.windows(2).any(|p| p[0] == p[1])
    }

    /// For each image, what its decoded size depends on, and where it is.
    fn image_uses(&self) -> HashMap<ImageId, ([f32; 4], Rect), QuickState> {
        let mut uses: HashMap<ImageId, ([f32; 4], Rect), QuickState> = HashMap::default();
        let (mut ts, mut stack) = (Affine::IDENTITY, Vec::new());
        let mut add = |command: &Command, ts: &Affine| {
            let (id, sampling, need) = match *command {
                Command::Image(n) => {
                    let Some(d) = self.images.get(n as usize) else { return };
                    (d.image, d.sampling, d.asks(ts))
                }
                Command::TiledImage(n) => {
                    let Some(d) = self.tiled_images.get(n as usize) else { return };
                    let tile = d.tiling.tile;
                    let need = match d.src {
                        None => {
                            let (w, h) = ts.stretch((tile.width, tile.height));
                            [w, h, 0.0, 0.0]
                        }
                        Some(s) => {
                            let (x, y) = ts.stretch((tile.width / s.width, tile.height / s.height));
                            [0.0, 0.0, x, y]
                        }
                    };
                    (d.image, d.sampling, need)
                }
                _ => return,
            };
            let need = match sampling {
                Sampling::Smooth => need,
                Sampling::Pixelated => [f32::INFINITY; 4],
            };
            let Some(place) = self.bounds(command) else { return };
            let place = ts.map_rect(&place);
            let known = uses.entry(id).or_insert(([0.0; 4], place));
            known.0.iter_mut().zip(need).for_each(|(k, n)| *k = k.max(n));
            known.1 = around(Some(known.1), place);
        };
        let mut commands = Skipping::new(self, self.packed());
        while let Some(command) = commands.next(|c| !c.images) {
            self.follow(&command, &mut ts, &mut stack);
            match command {
                Command::PushMask(n) => self.mask_parts(n).iter().for_each(|p| add(&p.content, &ts)),
                _ => add(&command, &ts),
            }
        }
        uses
    }

    /// Also tells whether images are drawn in what differs, or transforms are
    /// set. The others are drawn in the same size.
    fn changed_commands(&self, other: &Self, reach: f32) -> Option<(Rect, bool)> {
        let same = |(x, y): (&Command, &Command)| self.same_command(x, other, y);
        let mut ts = Affine::IDENTITY;
        let mut stack = Vec::new();
        let mut area: Option<Rect> = None;
        // Adds what differs in a nested list.
        let look = |x: &Command, y: &Command, ts: &Affine, area: &mut Option<Rect>| {
            let (Command::List(i), Command::List(j)) = (x, y) else {
                return;
            };
            let pair = self.nested.get(*i as usize).zip(other.nested.get(*j as usize));
            if let Some(r) = pair.and_then(|(s, t)| s.changed_area(t)) {
                *area = Some(around(*area, ts.map_rect(&r)));
            }
        };
        let reached = |a: Rect| if reach > 0.0 { a.inflate(reach) } else { a };
        let (mut a, mut b) = (self.packed(), other.packed());
        let mut start = 0;
        let mut nesting = Nesting::default();
        let (mut a, mut b): (Vec<_>, Vec<_>) = loop {
            match (a.next(), b.next()) {
                (None, None) => return area.map(|a| (reached(a), false)),
                (Some(x), Some(y)) if same((&x, &y)) => {
                    start += 1;
                    nesting.see(&x);
                    self.follow(&x, &mut ts, &mut stack);
                    look(&x, &y, &ts, &mut area);
                }
                (x, y) => break (x.into_iter().chain(a).collect(), y.into_iter().chain(b).collect()),
            }
        };
        let tail = a.iter().rev().zip(b.iter().rev());
        let mut tail = tail.take_while(|p| same(*p)).count();
        let everything = Rect::new(-1e9, -1e9, 2e9, 2e9);
        // What the painter leaves out of a list that is wrong depends on the
        // region, so that no part of its picture can be kept.
        if !nesting.clone().follow(&a).is_whole() || !nesting.follow(&b).is_whole() {
            return Some((everything, false));
        }
        // What is open after the commands in between, and how many of those
        // that were open before are closed by then.
        let depth = |middle: &[Command]| {
            middle.iter().fold((0i32, 0i32), |(open, closed), c| {
                let open = open + c.nesting();
                (open, closed.max(-open))
            })
        };
        let (x, y) = (depth(&a[..a.len() - tail]), depth(&b[..b.len() - tail]));
        if x.0 != y.0 {
            return Some((everything, false));
        }
        let (mut open, closed) = (x.0, x.1.max(y.1));
        if closed > 0 {
            // Back to where the outermost of them was opened.
            let before: Vec<Command> = self.packed().take(start).collect();
            let mut level = 0;
            let opened = before.iter().rposition(|c| {
                level += c.nesting();
                level == closed
            });
            let Some(at) = opened else {
                return Some((everything, false));
            };
            // The numbers in commands are those of their own list.
            a.splice(..0, before[at..].iter().copied());
            b.splice(..0, other.packed().take(start).skip(at));
            (ts, stack) = (Affine::IDENTITY, Vec::new());
            before[..at].iter().for_each(|c| self.follow(c, &mut ts, &mut stack));
            open += closed;
        }
        while open > 0 {
            if tail == 0 {
                return Some((everything, false));
            }
            open += a[a.len() - tail].nesting();
            tail -= 1;
        }
        let mut images = false;
        for (list, middle) in [(self, &a[..a.len() - tail]), (other, &b[..b.len() - tail])] {
            let (mut ts, mut stack) = (ts, Vec::new());
            for command in middle {
                list.follow(command, &mut ts, &mut stack);
                images |= matches!(
                    command,
                    Command::Image(_) | Command::TiledImage(_) | Command::PushMask(_) | Command::PushTransform(_)
                );
                let Some(b) = list.bounds(command).filter(|b| !b.is_empty()) else {
                    continue;
                };
                let b = ts.map_rect(&b);
                if !(b.x + b.y + b.width + b.height).is_finite() {
                    return Some((everything, false));
                }
                area = Some(around(area, b));
            }
        }
        if !self.nested.is_empty() {
            // What is in between has closed all that it opened.
            let tail = a[a.len() - tail..].iter().zip(&b[b.len() - tail..]);
            for (x, y) in tail {
                self.follow(x, &mut ts, &mut stack);
                look(x, y, &ts, &mut area);
            }
        }
        area.map(|a| (reached(a), images))
    }

    /// Where a part of an image shows, in the coordinates of the list. `None`
    /// if it is not used. `size` is that of the whole image.
    ///
    /// For canvases, whose pixels change while the list stays the same; see
    /// [`CanvasSurface::take_damage`](crate::CanvasSurface::take_damage).
    pub fn image_area(&self, image: ImageId, size: (u32, u32), part: DeviceRect) -> Option<Rect> {
        let mut ts = Affine::IDENTITY;
        let mut stack = Vec::new();
        let mut area: Option<Rect> = None;
        let mut commands = self.packed();
        while let Some(command) = commands.next() {
            self.follow(&command, &mut ts, &mut stack);
            let place = |d: &ImageDraw| {
                let all = Rect::new(0.0, 0.0, size.0 as f32, size.1 as f32);
                let src = d.src.unwrap_or(all);
                let (kx, ky) = (d.dest.width / src.width, d.dest.height / src.height);
                // Smoothing reads one pixel around.
                let r = Rect::new(part.x as f32, part.y as f32, part.width as f32, part.height as f32);
                let r = r.inflate(1.0);
                Rect::from_edges(
                    (d.dest.x + (r.x - src.x) * kx).max(d.dest.x),
                    (d.dest.y + (r.y - src.y) * ky).max(d.dest.y),
                    (d.dest.x + (r.right() - src.x) * kx).min(d.dest.right()),
                    (d.dest.y + (r.bottom() - src.y) * ky).min(d.dest.bottom()),
                )
            };
            let used = match &command {
                Command::Image(n) => self.images.get(*n as usize).filter(|d| d.image == image).map(place),
                Command::TiledImage(n) => {
                    let tiled = self.tiled_images.get(*n as usize);
                    tiled.filter(|d| d.image == image).and_then(|_| self.bounds(&command))
                }
                _ => None,
            };
            let Some(r) = used.filter(|r| !r.is_empty() && ts.is_finite()) else {
                continue;
            };
            let r = ts.map_rect(&r);
            area = Some(around(area, r));
        }
        let reach = self.filter_reach();
        area.map(|a| if reach > 0.0 { a.inflate(reach) } else { a })
    }

    /// Applies transform commands to `ts`.
    pub(crate) fn follow(&self, command: &Command, ts: &mut Affine, stack: &mut Vec<Affine>) {
        match *command {
            Command::PushTransform(n) => {
                stack.push(*ts);
                if let Some(t) = self.transforms.get(n as usize) {
                    *ts = ts.concat(t);
                }
            }
            Command::PopTransform => *ts = stack.pop().unwrap_or(*ts),
            _ => {}
        }
    }

    /// Whether two commands, each with what it refers to, are the same. For
    /// nested lists only the place counts.
    fn same_command(&self, a: &Command, other: &Self, b: &Command) -> bool {
        fn entry<T: PartialEq>(x: &[T], i: u32, y: &[T], j: u32) -> bool {
            x.get(i as usize) == y.get(j as usize)
        }
        match (*a, *b) {
            (Command::FillRoundedRect(i, c), Command::FillRoundedRect(j, d)) => {
                c == d && self.rounded_at(i) == other.rounded_at(j)
            }
            (Command::PushClipRoundedRect(i), Command::PushClipRoundedRect(j)) => {
                self.rounded_at(i) == other.rounded_at(j)
            }
            (Command::Border(i), Command::Border(j)) => self.border_at(i) == other.border_at(j),
            (Command::Image(i), Command::Image(j)) => entry(&self.images, i, &other.images, j),
            (Command::BoxShadow(i), Command::BoxShadow(j)) => {
                entry(&self.shadows, i, &other.shadows, j)
            }
            (Command::InsetShadow(i), Command::InsetShadow(j)) => {
                entry(&self.inset_shadows, i, &other.inset_shadows, j)
            }
            (Command::PushTransform(i), Command::PushTransform(j)) => {
                entry(&self.transforms, i, &other.transforms, j)
            }
            (Command::TiledImage(i), Command::TiledImage(j)) => {
                entry(&self.tiled_images, i, &other.tiled_images, j)
            }
            (Command::TextRun(i), Command::TextRun(j)) => {
                let run = |l: &Self, place: u32| {
                    let (head, glyphs) = l.stream.run(place);
                    let style = l.text_styles.get(head.style as usize).copied();
                    let count = glyphs.size_hint().0;
                    (style, head.origin, head.width, head.min, head.max, count)
                };
                run(self, i) == run(other, j)
                    && self.stream.glyph_bytes(i) == other.stream.glyph_bytes(j)
            }
            (Command::LinearGradient(i), Command::LinearGradient(j)) => {
                let (Some(s), Some(t)) = (
                    self.gradients.get(i as usize),
                    other.gradients.get(j as usize),
                ) else {
                    return false;
                };
                (s.rect, s.start, s.end) == (t.rect, t.start, t.end)
                    && self.stops(s) == other.stops(t)
            }
            (Command::Gradient(i), Command::Gradient(j)) => {
                let (Some(s), Some(t)) = (
                    self.any_gradients.get(i as usize),
                    other.any_gradients.get(j as usize),
                ) else {
                    return false;
                };
                (s.area, s.kind, s.repeating, s.tile) == (t.area, t.kind, t.repeating, t.tile)
                    && self.gradient_stops(s) == other.gradient_stops(t)
            }
            (Command::PushMask(i), Command::PushMask(j)) => {
                let (s, t) = (self.mask_parts(i), other.mask_parts(j));
                s.len() == t.len()
                    && s.iter().zip(t).all(|(s, t)| {
                        (s.mode, s.composite) == (t.mode, t.composite)
                            && self.same_command(&s.content, other, &t.content)
                    })
            }
            (Command::PushClipPath(i), Command::PushClipPath(j)) => {
                entry(&self.clip_paths, i, &other.clip_paths, j)
            }
            (Command::PushFilter(i), Command::PushFilter(j)) => self.filters(i) == other.filters(j),
            (Command::Backdrop(i), Command::Backdrop(j)) => {
                let find = |l: &Self, i: u32| l.backdrops.get(i as usize).copied();
                match (find(self, i), find(other, j)) {
                    (Some(s), Some(t)) => {
                        (s.shape, s.opacity, s.groups) == (t.shape, t.opacity, t.groups)
                            && self.filters(s.filters) == other.filters(t.filters)
                    }
                    _ => false,
                }
            }
            (Command::List(i), Command::List(j)) => {
                let pair = self.nested.get(i as usize).zip(other.nested.get(j as usize));
                pair.is_some_and(|(s, t)| s.same_place(t))
            }
            // The rest refers to nothing.
            (
                Command::FillRect(..)
                | Command::PushClipRect(_)
                | Command::PopClip
                | Command::PushOpacity(_)
                | Command::PushBlend(_)
                | Command::PopLayer
                | Command::PopTransform,
                _,
            ) => a == b,
            _ => false,
        }
    }

    /// Area a drawing command can touch, in its own coordinates. `None` for
    /// commands that only change state.
    pub(crate) fn bounds(&self, command: &Command) -> Option<Rect> {
        Some(match *command {
            Command::FillRect(rect, _) => rect,
            Command::FillRoundedRect(at, _) | Command::Border(at) => self.stream.rect(at),
            Command::TextRun(at) => {
                let (t, _) = self.stream.run(at);
                t.reach(self.text_styles.get(t.style as usize)?.reach())
            }
            Command::Image(i) => self.images.get(i as usize)?.dest,
            Command::LinearGradient(i) => self.gradients.get(i as usize)?.rect,
            Command::BoxShadow(i) => {
                let s = self.shadows.get(i as usize)?;
                let r = s.rect.inflate(s.spread + s.blur.max(0.0) * 1.5 + 2.0);
                Rect::new(r.x + s.offset.x, r.y + s.offset.y, r.width, r.height)
            }
            Command::InsetShadow(i) => self.inset_shadows.get(i as usize)?.rect,
            Command::Gradient(i) => self.any_gradients.get(i as usize)?.area,
            Command::TiledImage(i) => self.tiled_images.get(i as usize)?.area,
            Command::Backdrop(i) => self.backdrops.get(i as usize)?.shape.rect,
            Command::List(i) => self.nested.get(i as usize)?.clip,
            _ => return None,
        })
    }
}

/// Whether two rectangles have a point in common, also at their edges.
fn meets(a: &Rect, b: &Rect) -> bool {
    a.x <= b.right() && b.x <= a.right() && a.y <= b.bottom() && b.y <= a.bottom()
}

/// The gradient line for a CSS angle (0 points up, 90 points right), sized so
/// that the corners get the end colours (CSS Images 3 section 3.1.1).
pub fn linear_gradient_line(rect: Rect, degrees: f32) -> (Point, Point) {
    let (sin, cos) = degrees.to_radians().sin_cos();
    let half = (rect.width * sin).abs() / 2.0 + (rect.height * cos).abs() / 2.0;
    let (cx, cy) = (rect.x + rect.width / 2.0, rect.y + rect.height / 2.0);
    (
        Point::new(cx - sin * half, cy + cos * half),
        Point::new(cx + sin * half, cy - cos * half),
    )
}

/// How far a CSS radial gradient reaches.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum RadialExtent {
    /// `closest-side`
    ClosestSide,
    /// `farthest-side`
    FarthestSide,
    /// `closest-corner`
    ClosestCorner,
    /// `farthest-corner`
    #[default]
    FarthestCorner,
}

/// The radii of a CSS radial gradient around `center` (CSS Images 3 section
/// 3.2.2), as a circle or an ellipse.
pub fn radial_gradient_radii(
    rect: Rect,
    center: Point,
    circle: bool,
    extent: RadialExtent,
) -> (f32, f32) {
    use RadialExtent::*;
    let near = |a: f32, b: f32| a.abs().min(b.abs());
    let far = |a: f32, b: f32| a.abs().max(b.abs());
    let (left, right) = (center.x - rect.x, rect.right() - center.x);
    let (top, bottom) = (center.y - rect.y, rect.bottom() - center.y);
    let (x, y) = match extent {
        ClosestSide | ClosestCorner => (near(left, right), near(top, bottom)),
        FarthestSide | FarthestCorner => (far(left, right), far(top, bottom)),
    };
    match (circle, extent) {
        (true, ClosestSide) => (x.min(y), x.min(y)),
        (true, FarthestSide) => (x.max(y), x.max(y)),
        (true, _) => (x.hypot(y), x.hypot(y)),
        (false, ClosestSide | FarthestSide) => (x, y),
        // The ellipse through the corner with the proportions of the matching
        // `*-side` one: scaled by the square root of two.
        (false, _) => (x * std::f32::consts::SQRT_2, y * std::f32::consts::SQRT_2),
    }
}

/// Lays out background tiles (CSS Backgrounds 3 sections 3.4 to 3.9).
///
/// `positioning` is the background positioning area, `size` the resolved
/// `background-size`, and `position` the resolved offset of the tile from the
/// top left of that area.
pub fn background_tiling(
    positioning: Rect,
    size: (f32, f32),
    position: Point,
    repeat_x: BackgroundRepeat,
    repeat_y: BackgroundRepeat,
) -> Tiling {
    // Returns start, size, whether to repeat, and the gap.
    let axis = |start: f32, room: f32, size: f32, offset: f32, repeat| {
        let fits = room / size;
        match repeat {
            BackgroundRepeat::NoRepeat => (start + offset, size, false, 0.0),
            BackgroundRepeat::Round if size > 0.0 && room > 0.0 => {
                (start + offset, room / fits.round().max(1.0), true, 0.0)
            }
            // A small tolerance keeps rounding from losing the last tile.
            BackgroundRepeat::Space if fits + 1e-3 >= 2.0 => {
                let count = (fits + 1e-3).floor();
                let gap = (room - count * size).max(0.0) / (count - 1.0);
                (start, size, true, gap)
            }
            // Only one fits: it is placed by `background-position`.
            BackgroundRepeat::Space => (start + offset, size, false, 0.0),
            _ => (start + offset, size, true, 0.0),
        }
    };
    let (x, width, repeat_x, gap_x) = axis(
        positioning.x,
        positioning.width,
        size.0,
        position.x,
        repeat_x,
    );
    let (y, height, repeat_y, gap_y) = axis(
        positioning.y,
        positioning.height,
        size.1,
        position.y,
        repeat_y,
    );
    Tiling {
        tile: Rect::new(x, y, width, height),
        repeat_x,
        repeat_y,
        spacing: Point::new(gap_x, gap_y),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_size_is_pinned() {
        // Rect (16) + Color (4) + tag, rounded up to the f32 alignment.
        assert_eq!(size_of::<Command>(), 24);
        assert_eq!(size_of::<PositionedGlyph>(), 12);
        assert!(size_of::<TextRun>() <= 56);
    }

    #[test]
    fn memory_is_what_the_commands_need() {
        let mut list = DisplayList::new();
        for i in 0..200_000 {
            list.fill_rect(Rect::new(0.0, i as f32, 1.0, 1.0), Color::BLACK);
        }
        // Kind, box in the short form and color, rounded up to a page.
        let used = 200_000 * 15;
        list.shrink_to_fit();
        // Every 24 of them make a chunk.
        assert!(list.memory_usage() - used <= 200_000 / 24 * 28 + (64 << 10));
        // Reading it all back is for tools, and counts.
        assert_eq!(list.commands().len(), 200_000);
        assert!(list.memory_usage() >= used + 200_000 * size_of::<Command>());
        list.pop_clip();
        assert!(list.memory_usage() < used * 2);
    }

    #[test]
    fn unpacked_tables_match_the_commands() {
        let mut list = DisplayList::new();
        let (r, radii) = (Rect::new(1.0, 2.0, 3.3, 4.0), CornerRadii::uniform(2.0));
        let side = BorderSide::new(1.0, Color::BLACK, LineStyle::Dashed);
        let border = Border {
            rect: r,
            radii,
            sides: [side; 4],
        };
        let line = Decoration {
            lines: DecorationLines::UNDERLINE,
            color: Color::BLACK,
            style: LineStyle::Solid,
            ..Decoration::default()
        };
        let glyph = |i: u16| PositionedGlyph {
            x: f32::from(i) * 7.3,
            y: 0.0,
            id: i,
        };
        list.push_clip_rounded_rect(r, radii);
        list.fill_rounded_rect(r, radii, Color::WHITE);
        for i in 0..3u16 {
            list.border(border);
            let at = Point::new(5.0, f32::from(i));
            let line = (i == 1).then_some(line);
            let glyphs = (0..i + 1).map(glyph);
            list.text_run(FontId(4), 12.5, Color::BLACK, at, 9.0, glyphs, line);
        }
        let c = list.commands();
        assert_eq!(c[0], Command::PushClipRoundedRect(0));
        assert_eq!(c[1], Command::FillRoundedRect(1, Color::WHITE));
        assert_eq!(c[6..], [Command::Border(2), Command::TextRun(2)]);
        assert_eq!(list.rounded_rects(), [RoundedRect { rect: r, radii }; 2]);
        assert_eq!(list.borders(), [border; 3]);
        for (i, t) in list.text_runs().iter().enumerate() {
            assert_eq!((t.font, t.size, t.origin.y), (FontId(4), 12.5, i as f32));
            assert_eq!(list.decoration(t), (i == 1).then_some(&line));
            let want: Vec<_> = (0..=i as u16).map(glyph).collect();
            assert_eq!(list.glyphs(t), want);
        }
        let mut other = list.clone();
        assert_eq!(list.changed_area(&other), None);
        other.skip_commands(1);
        assert_eq!(other.commands().len(), 7);
        assert!(list.changed_area(&other).is_some());
    }

    #[test]
    fn radial_sizes_follow_css() {
        let r = Rect::new(0.0, 0.0, 100.0, 60.0);
        let c = Point::new(20.0, 30.0);
        let radii = |circle, extent| radial_gradient_radii(r, c, circle, extent);
        assert_eq!(radii(true, RadialExtent::ClosestSide), (20.0, 20.0));
        assert_eq!(radii(true, RadialExtent::FarthestSide), (80.0, 80.0));
        assert_eq!(radii(false, RadialExtent::FarthestSide), (80.0, 30.0));
        let (x, _) = radii(true, RadialExtent::FarthestCorner);
        assert!((x - 80f32.hypot(30.0)).abs() < 1e-3);
        // The corner lies on the ellipse.
        let (x, y) = radii(false, RadialExtent::FarthestCorner);
        assert!(((80.0 / x).powi(2) + (30.0 / y).powi(2) - 1.0).abs() < 1e-4);
    }

    #[test]
    fn background_tiles_follow_css() {
        use BackgroundRepeat::*;
        let area = Rect::new(10.0, 0.0, 100.0, 100.0);
        let at = Point::new(5.0, 7.0);
        let t = background_tiling(area, (30.0, 30.0), at, Space, NoRepeat);
        assert_eq!(t.tile, Rect::new(10.0, 7.0, 30.0, 30.0));
        assert!((t.spacing.x - 5.0).abs() < 1e-3);
        assert!(t.repeat_x && !t.repeat_y);
        let t = background_tiling(area, (30.0, 60.0), at, Round, Space);
        assert!((t.tile.width - 100.0 / 3.0).abs() < 1e-3);
        assert_eq!((t.tile.y, t.repeat_y), (7.0, false));
    }

    #[test]
    fn gradient_line_follows_css() {
        let r = Rect::new(0.0, 0.0, 100.0, 50.0);
        let (s, e) = linear_gradient_line(r, 90.0);
        assert!((s.x - 0.0).abs() < 1e-3 && (e.x - 100.0).abs() < 1e-3);
        let (s, e) = linear_gradient_line(r, 180.0);
        assert!((s.y - 0.0).abs() < 1e-3 && (e.y - 50.0).abs() < 1e-3);
    }
}
