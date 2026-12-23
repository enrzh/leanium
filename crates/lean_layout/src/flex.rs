//! Flex and grid containers. The placement algorithms come from `taffy`; this
//! module lends it the box tree for one container at a time and answers its
//! questions about the items with our own layout.

use std::rc::Rc;

use lean_style::{
    Align, BoxSizing, ComputedStyle, Direction, FlexBasis, FlexDirection, FlexWrap, GridLine,
    GridRepeat, GridTrack, LengthOrAuto, LengthPercentage, Overflow, Size as Dim, TrackBreadth,
    TrackSize,
};
use taffy::{
    AlignContent, AlignItems, AlignmentSafety, AvailableSpace, Baselines, Dimension, GridPlacement,
    GridTemplateArea, GridTemplateAreas, GridTemplateComponent, GridTemplateRepetition, Layout,
    LayoutInput, LayoutOutput, Line, MaxTrackSizingFunction, MinMax, MinTrackSizingFunction,
    NodeId, RepetitionCount, RequestedAxis, RunMode, SizingMode, TrackSizingFunction,
};

use lean_sys::PageVec;

use crate::boxes::*;
use crate::engine::{finite, Cb, Edges, Engine, Laid};

type Name = Rc<str>;
type Style = taffy::Style<Name>;
type Lp = taffy::LengthPercentage;
type Lpa = taffy::LengthPercentageAuto;

/// Line numbers and spans beyond this are cut off.
const MAX_LINE: i32 = 1000;
/// Grids with more rows than this are stacked instead.
const MAX_ROWS: u32 = 20_000;

/// Height of the items that [`settle_rows`] adds: practically nothing.
const SPECK: f32 = 0.004;

/// Number of rows of a template without automatic repetitions.
fn explicit_rows(list: &[GridTemplateComponent<Name>]) -> Option<usize> {
    let mut n = 0;
    for t in list {
        n += match t {
            GridTemplateComponent::Single(_) => 1,
            GridTemplateComponent::Repeat(r) => match r.count {
                RepetitionCount::Count(k) => k as usize * r.tracks.len(),
                _ => return None,
            },
        };
    }
    Some(n)
}

/// The growth limit of a row is infinite until an item gives it one (CSS
/// Grid 2 section 12.5). `taffy` 0.17 forgets to set it if the item that does
/// so spans several rows and is exactly as high as they are; items that span
/// even more rows then put their height into the wrong ones. Specks in the
/// rows of such an item set a limit early. They have no box (`NONE`).
fn settle_rows(style: &Style, items: &mut Items) {
    let several = |s: &Style| {
        matches!(s.grid_row.start, GridPlacement::Line(_))
            && !matches!(s.grid_row.end, GridPlacement::Auto)
    };
    if !items.styles.iter().any(several) {
        return;
    }
    let Some(rows) = explicit_rows(&style.grid_template_rows).filter(|n| *n > 1) else {
        return;
    };
    let line = |n: i16| match n {
        0 => None,
        n if n > 0 => Some(n as usize - 1),
        n => (rows + 1).checked_sub(n.unsigned_abs() as usize),
    };
    let range = |s: &Style| {
        let GridPlacement::Line(a) = s.grid_row.start else {
            return None;
        };
        let a = line(a.as_i16())?;
        let z = match &s.grid_row.end {
            GridPlacement::Line(z) => line(z.as_i16())?,
            GridPlacement::Span(n) => a + *n as usize,
            GridPlacement::Auto => a + 1,
            _ => return None,
        };
        let (a, z) = (a.min(z), a.max(z));
        (a < z && z <= rows).then_some((a, z))
    };
    // The most rows of an item in a row; items of one row settle it.
    let mut longest = vec![0; rows];
    let mut settled = vec![false; rows];
    for (a, z) in items.iter().filter_map(|i| range(i.1)) {
        longest[a..z].iter_mut().for_each(|n| *n = (z - a).max(*n));
        settled[a] |= z == a + 1;
    }
    let mut specks = Vec::new();
    for (_, s) in items.iter() {
        let Some((a, z)) = range(s).filter(|(a, z)| z - a > 1) else {
            continue;
        };
        if settled[a..z].contains(&true) || longest[a..z].iter().all(|n| *n <= z - a) {
            continue;
        }
        for r in a..z {
            settled[r] = true;
            let speck = Style {
                size: taffy::Size {
                    width: Dimension::length(0.0),
                    height: Dimension::length(SPECK),
                },
                grid_row: Line {
                    start: GridPlacement::Line((r as i16 + 1).into()),
                    end: GridPlacement::Auto,
                },
                grid_column: s.grid_column.clone(),
                align_self: Some(AlignItems::START),
                justify_self: Some(AlignItems::START),
                ..Style::DEFAULT
            };
            specks.push(speck);
        }
    }
    for speck in specks {
        items.push(NONE, speck);
    }
}

/// Items with their styles. Neighbours are mostly alike, and a style takes
/// half a kilobyte, so equal ones in a row are stored once.
#[derive(Clone, Default)]
struct Items {
    /// Box, or `NONE`, and index into `styles`.
    list: PageVec<(u32, u32)>,
    styles: Vec<Style>,
}

impl Items {
    fn push(&mut self, id: u32, style: Style) {
        if self.styles.last() != Some(&style) {
            self.styles.push(style);
        }
        self.list.push((id, self.styles.len() as u32 - 1));
    }

    fn iter(&self) -> impl Iterator<Item = (u32, &Style)> {
        self.list
            .iter()
            .map(|&(id, s)| (id, &self.styles[s as usize]))
    }

    fn style(&self, i: usize) -> Option<&Style> {
        self.styles.get(self.list.get(i)?.1 as usize)
    }

    fn id(&self, i: usize) -> Option<u32> {
        self.list.get(i).map(|i| i.0)
    }
}

/// One container and its items, as `taffy` sees them. Node 0 is the
/// container, node `i + 1` is item `i`.
struct Container<'e, 'a> {
    engine: &'e mut Engine<'a>,
    /// The box of the container.
    id: u32,
    style: Style,
    items: Items,
}

fn node(i: usize) -> NodeId {
    NodeId::from(i)
}

impl Container<'_, '_> {
    fn style_of(&self, id: NodeId) -> &Style {
        match usize::from(id) {
            0 => &self.style,
            i => self.items.style(i - 1).unwrap_or(&self.style),
        }
    }
}

impl taffy::TraversePartialTree for Container<'_, '_> {
    type ChildIter<'a>
        = std::iter::Map<std::ops::Range<usize>, fn(usize) -> NodeId>
    where
        Self: 'a;

    fn child_ids(&self, _: NodeId) -> Self::ChildIter<'_> {
        (1..self.items.list.len() + 1).map(node as fn(usize) -> NodeId)
    }
    fn child_count(&self, _: NodeId) -> usize {
        self.items.list.len()
    }
    fn get_child_id(&self, _: NodeId, index: usize) -> NodeId {
        node(index + 1)
    }
}

impl taffy::LayoutPartialTree for Container<'_, '_> {
    type CoreContainerStyle<'a>
        = &'a Style
    where
        Self: 'a;
    type CustomIdent = Name;

    fn get_core_container_style(&self, id: NodeId) -> &Style {
        self.style_of(id)
    }

    fn set_unrounded_layout(&mut self, id: NodeId, layout: &Layout) {
        let Some(id) = usize::from(id)
            .checked_sub(1)
            .and_then(|i| self.items.id(i))
            .filter(|i| *i != NONE)
        else {
            return;
        };
        self.engine
            .set_size(id, finite(layout.size.width), layout.size.height);
        let b = self.engine.t.m(id);
        (b.x, b.y) = (finite(layout.location.x), finite(layout.location.y));
    }

    fn compute_child_layout(&mut self, id: NodeId, input: LayoutInput) -> LayoutOutput {
        let item = usize::from(id)
            .checked_sub(1)
            .and_then(|i| self.items.id(i));
        match item {
            Some(NONE) => output(0.0, SPECK, None, None),
            Some(id) if input.run_mode != RunMode::PerformHiddenLayout => {
                self.engine.layout_item(id, &input)
            }
            _ => LayoutOutput::HIDDEN,
        }
    }
}

impl taffy::LayoutFlexboxContainer for Container<'_, '_> {
    type FlexboxContainerStyle<'a>
        = &'a Style
    where
        Self: 'a;
    type FlexboxItemStyle<'a>
        = &'a Style
    where
        Self: 'a;
    fn get_flexbox_container_style(&self, id: NodeId) -> &Style {
        self.style_of(id)
    }
    fn get_flexbox_child_style(&self, id: NodeId) -> &Style {
        self.style_of(id)
    }
}

impl taffy::LayoutGridContainer for Container<'_, '_> {
    type GridContainerStyle<'a>
        = &'a Style
    where
        Self: 'a;
    type GridItemStyle<'a>
        = &'a Style
    where
        Self: 'a;
    fn set_detailed_grid_info(&mut self, _: NodeId, mut info: Tracks) {
        if !self.engine.dry {
            info.items = Vec::new();
            info.rows.positions.shrink_to_fit();
            info.columns.positions.shrink_to_fit();
            self.engine.t.grids.insert(self.id, Rc::new(info));
        }
    }

    fn get_grid_container_style(&self, id: NodeId) -> &Style {
        self.style_of(id)
    }
    fn get_grid_child_style(&self, id: NodeId) -> &Style {
        self.style_of(id)
    }
}

/// A percentage stays one; `calc()` with a percentage is resolved right away
/// against the container (`taffy` would need a callback).
fn length(l: &LengthPercentage, basis: Option<f32>) -> (bool, f32) {
    match l {
        LengthPercentage::Percent(p) => (true, finite(*p)),
        l => (false, finite(l.resolve(basis.unwrap_or(0.0)))),
    }
}

fn lp(l: &LengthPercentage, basis: Option<f32>) -> Lp {
    match length(l, basis) {
        (true, v) => Lp::percent(v),
        (false, v) => Lp::length(v),
    }
}

fn lpa(l: &LengthOrAuto, basis: Option<f32>) -> Lpa {
    match l {
        LengthOrAuto::Auto => Lpa::auto(),
        LengthOrAuto::Length(l) => match length(l, basis) {
            (true, v) => Lpa::percent(v),
            (false, v) => Lpa::length(v),
        },
    }
}

fn items(a: Align) -> AlignItems {
    let (a, safe) = a.safety();
    let to = match a {
        Align::Start | Align::SelfStart | Align::Left => AlignItems::START,
        Align::End | Align::SelfEnd | Align::Right => AlignItems::END,
        Align::FlexStart => AlignItems::FLEX_START,
        Align::FlexEnd => AlignItems::FLEX_END,
        Align::Center => AlignItems::CENTER,
        Align::Baseline => AlignItems::BASELINE,
        Align::LastBaseline => AlignItems::END,
        Align::Stretch => AlignItems::STRETCH,
        _ => AlignItems::NORMAL,
    };
    match safe {
        true => to.with_safety(AlignmentSafety::Safe),
        false => to,
    }
}

fn content(a: Align) -> AlignContent {
    let (a, safe) = a.safety();
    let to = match a {
        Align::Start | Align::Left => AlignContent::START,
        Align::End | Align::Right => AlignContent::END,
        Align::FlexStart => AlignContent::FLEX_START,
        Align::FlexEnd => AlignContent::FLEX_END,
        Align::Center => AlignContent::CENTER,
        Align::Stretch => AlignContent::STRETCH,
        Align::SpaceBetween => AlignContent::SPACE_BETWEEN,
        Align::SpaceAround => AlignContent::SPACE_AROUND,
        Align::SpaceEvenly => AlignContent::SPACE_EVENLY,
        _ => AlignContent::NORMAL,
    };
    match safe {
        true => to.with_safety(AlignmentSafety::Safe),
        false => to,
    }
}

fn track(t: &TrackSize, basis: Option<f32>) -> TrackSizingFunction {
    use {MaxTrackSizingFunction as Max, MinTrackSizingFunction as Min};
    let min = |b: &TrackBreadth| match b {
        TrackBreadth::Length(l) => match length(l, basis) {
            (true, v) => Min::percent(v.max(0.0)),
            (false, v) => Min::length(v.max(0.0)),
        },
        TrackBreadth::MinContent => Min::min_content(),
        TrackBreadth::MaxContent => Min::max_content(),
        TrackBreadth::Auto | TrackBreadth::Fr(_) => Min::auto(),
    };
    let max = |b: &TrackBreadth| match b {
        TrackBreadth::Length(l) => match length(l, basis) {
            (true, v) => Max::percent(v.max(0.0)),
            (false, v) => Max::length(v.max(0.0)),
        },
        TrackBreadth::MinContent => Max::min_content(),
        TrackBreadth::MaxContent => Max::max_content(),
        TrackBreadth::Auto => Max::auto(),
        TrackBreadth::Fr(v) => Max::fr(finite(*v).max(0.0)),
    };
    match t {
        TrackSize::Breadth(b) => MinMax {
            min: min(b),
            max: max(b),
        },
        TrackSize::MinMax(a, b) => MinMax {
            min: min(a),
            max: max(b),
        },
        TrackSize::FitContent(l) => MinMax {
            min: Min::auto(),
            max: match length(l, basis) {
                (true, v) => Max::fit_content_percent(v.max(0.0)),
                (false, v) => Max::fit_content_px(v.max(0.0)),
            },
        },
    }
}

/// Tracks of a template and the names of the lines around them.
fn template(
    list: &[GridTrack],
    basis: Option<f32>,
) -> (Vec<GridTemplateComponent<Name>>, Vec<Vec<Name>>) {
    let (mut tracks, mut names) = (Vec::new(), vec![Vec::new()]);
    let mut named = false;
    for t in list {
        match t {
            GridTrack::LineNames(n) => {
                named = true;
                if let Some(last) = names.last_mut() {
                    last.extend(n.iter().cloned());
                }
                continue;
            }
            GridTrack::Size(s) => tracks.push(GridTemplateComponent::Single(track(s, basis))),
            GridTrack::Repeat(count, list) => {
                let mut sizes = Vec::new();
                let mut line_names = vec![Vec::new()];
                for t in list.iter() {
                    match t {
                        GridTrack::Size(s) => {
                            sizes.push(track(s, basis));
                            line_names.push(Vec::new());
                        }
                        GridTrack::LineNames(n) => {
                            if let Some(last) = line_names.last_mut() {
                                last.extend(n.iter().cloned());
                            }
                        }
                        GridTrack::Repeat(..) => {}
                    }
                }
                if sizes.is_empty() {
                    continue;
                }
                named |= line_names.iter().any(|n| !n.is_empty());
                let count = match count {
                    GridRepeat::Count(n) => RepetitionCount::Count((*n).clamp(1, MAX_LINE as u16)),
                    GridRepeat::AutoFill => RepetitionCount::AutoFill,
                    GridRepeat::AutoFit => RepetitionCount::AutoFit,
                };
                tracks.push(GridTemplateComponent::Repeat(GridTemplateRepetition {
                    count,
                    tracks: sizes,
                    line_names,
                }));
            }
        }
        names.push(Vec::new());
    }
    if !named {
        names.clear();
    }
    (tracks, names)
}

pub fn placement(l: &GridLine) -> GridPlacement<Name> {
    let line = |n: i32| n.clamp(-MAX_LINE, MAX_LINE) as i16;
    let span = |n: u32| n.clamp(1, MAX_LINE as u32) as u16;
    match l {
        GridLine::Auto | GridLine::Line(0) => GridPlacement::Auto,
        GridLine::Line(n) => GridPlacement::Line(line(*n).into()),
        GridLine::Span(n) => GridPlacement::Span(span(*n)),
        // 0 means "no number", which looks for an area of that name first.
        GridLine::Named(name, 0) => GridPlacement::NamedLine(name.clone(), 0),
        GridLine::Named(name, n) => GridPlacement::NamedLine(name.clone(), line(*n)),
        GridLine::SpanNamed(name, n) => GridPlacement::NamedSpan(name.clone(), span(*n)),
    }
}

impl<'a> Engine<'a> {
    /// In-flow children in `order`-modified order.
    fn flex_items(&self, id: u32) -> Vec<u32> {
        let mut v: Vec<u32> = self
            .t
            .children(id)
            .filter(|&c| !self.t.b(c).has(ABS))
            .collect();
        if v.iter().any(|&c| self.st(c).rare.order != 0) {
            v.sort_by_key(|&c| self.st(c).rare.order);
        }
        v
    }

    fn container_style(&self, id: u32, w: Option<f32>, h: Option<f32>, e: &Edges) -> Style {
        let st = self.st(id);
        let r = &st.rare;
        let px = |v: [f32; 4]| taffy::Rect {
            top: Lp::length(v[0]),
            right: Lp::length(v[1]),
            bottom: Lp::length(v[2]),
            left: Lp::length(v[3]),
        };
        let mut s = Style {
            padding: px(e.padding),
            border: px(e.border),
            direction: match st.text.direction {
                Direction::Ltr => taffy::Direction::Ltr,
                Direction::Rtl => taffy::Direction::Rtl,
            },
            align_items: items(r.align_items),
            justify_items: items(r.justify_items),
            align_content: content(r.align_content),
            justify_content: content(r.justify_content),
            gap: taffy::Size {
                width: lp(&r.column_gap, w),
                height: lp(&r.row_gap, h),
            },
            flex_direction: match r.flex_direction {
                FlexDirection::Row => taffy::FlexDirection::Row,
                FlexDirection::RowReverse => taffy::FlexDirection::RowReverse,
                FlexDirection::Column => taffy::FlexDirection::Column,
                FlexDirection::ColumnReverse => taffy::FlexDirection::ColumnReverse,
            },
            flex_wrap: match r.flex_wrap {
                FlexWrap::Nowrap => taffy::FlexWrap::NoWrap,
                FlexWrap::Wrap => taffy::FlexWrap::Wrap,
                FlexWrap::WrapReverse => taffy::FlexWrap::WrapReverse,
            },
            ..Style::DEFAULT
        };
        if self.t.b(id).kind == Kind::Grid {
            s.display = taffy::Display::Grid;
            let (columns, names) = template(&r.grid_template_columns, w);
            (s.grid_template_columns, s.grid_template_column_names) = (columns, names);
            let (rows, names) = template(&r.grid_template_rows, h);
            (s.grid_template_rows, s.grid_template_row_names) = (rows, names);
            s.grid_auto_columns = r.grid_auto_columns.iter().map(|t| track(t, w)).collect();
            s.grid_auto_rows = r.grid_auto_rows.iter().map(|t| track(t, h)).collect();
            s.grid_auto_flow = match (r.grid_auto_flow.column, r.grid_auto_flow.dense) {
                (false, false) => taffy::GridAutoFlow::Row,
                (false, true) => taffy::GridAutoFlow::RowDense,
                (true, false) => taffy::GridAutoFlow::Column,
                (true, true) => taffy::GridAutoFlow::ColumnDense,
            };
            let cut = |v: u32| v.min(MAX_LINE as u32) as u16;
            s.grid_template_areas = r.grid_template_areas.as_ref().map(|a| GridTemplateAreas {
                areas: a
                    .areas
                    .iter()
                    .map(|k| GridTemplateArea {
                        name: k.name.clone(),
                        row_start: cut(k.row_start),
                        row_end: cut(k.row_end),
                        column_start: cut(k.column_start),
                        column_end: cut(k.column_end),
                    })
                    .collect(),
                row_count: cut(a.rows),
                column_count: cut(a.columns),
            });
        } else {
            s.display = taffy::Display::Flex;
        }
        s
    }

    fn item_style(&mut self, id: u32, grid: bool, w: Option<f32>, h: Option<f32>) -> Style {
        let st = self.st(id);
        let b = *self.t.b(id);
        let (l, r) = (&*st.layout, &*st.rare);
        let e = self.edges(id, w.unwrap_or(0.0));
        let content_box = l.box_sizing == BoxSizing::ContentBox;
        // Scrollbars take their room, which is in the edges, from the content.
        let bars = match content_box {
            true => crate::finish::gutter(self.t, id, st),
            false => [0.0; 4],
        };
        // Keywords become lengths; intrinsic sizes include the edges.
        let mut keyword = |s: &Dim| -> Option<f32> {
            let v = match s {
                Dim::MinContent => self.content_sizes(id).0,
                Dim::MaxContent => self.content_sizes(id).1,
                Dim::FitContent => {
                    let (min, max) = self.content_sizes(id);
                    max.min(w.unwrap_or(max).max(min))
                }
                _ => return None,
            };
            Some(if content_box { (v - e.x()).max(0.0) } else { v })
        };
        let mut width = |s: &Dim| match s {
            Dim::Length(v) => match length(v, w) {
                (true, v) => Dimension::percent(v.max(0.0)),
                (false, v) => Dimension::length((v - bars[1] - bars[3]).max(0.0)),
            },
            Dim::Stretch => Dimension::stretch(),
            s => keyword(s).map_or(Dimension::auto(), Dimension::length),
        };
        let size_w = width(&l.width);
        let limit = |d: Dimension, s: &Dim| match (s, d.into_option()) {
            (Dim::Length(LengthPercentage::Percent(p)), _) => Lpa::percent(p.max(0.0)),
            (_, Some(v)) => Lpa::length(v),
            _ => Lpa::auto(),
        };
        let limits = [&l.min_width, &l.max_width].map(|s| match s {
            Dim::Auto | Dim::None | Dim::Stretch => Lpa::auto(),
            s => limit(width(s), s),
        });
        let height = |s: &Dim| match s {
            Dim::Length(LengthPercentage::Px(v)) => {
                Some((false, (finite(*v) - bars[0] - bars[2]).max(0.0)))
            }
            Dim::Length(LengthPercentage::Percent(v)) => Some((true, finite(*v).max(0.0))),
            Dim::Length(v) => h.map(|h| (false, finite(v.resolve(h)).max(0.0))),
            _ => None,
        };
        let limit_h = |s: &Dim| match height(s) {
            Some((true, v)) => Lpa::percent(v),
            Some((false, v)) => Lpa::length(v),
            None => Lpa::auto(),
        };
        let size_h = match height(&l.height) {
            Some((true, v)) => Dimension::percent(v),
            Some((false, v)) => Dimension::length(v),
            None => Dimension::auto(),
        };
        let (m, p) = (st.margin(), st.padding());
        let natural = self
            .t
            .replaced
            .get(b.aux as usize)
            .filter(|_| b.kind == Kind::Replaced)
            .and_then(|v| v.ratio);
        let ratio = if r.aspect_ratio.auto {
            natural.or(r.aspect_ratio.ratio)
        } else {
            r.aspect_ratio.ratio
        };
        let align = |a: Align| (a != Align::Auto).then(|| items(a));
        let field = matches!(b.kind, Kind::Replaced | Kind::Control);
        let mut s = Style {
            item_is_table: b.kind == Kind::Table,
            item_is_replaced: b.kind == Kind::Replaced,
            box_sizing: match content_box {
                true => taffy::BoxSizing::ContentBox,
                false => taffy::BoxSizing::BorderBox,
            },
            overflow: match b.has(CLIP) {
                // This is no scroll container; fields and frames have a
                // size to shrink from.
                true if !field
                    && l.overflow_x == Overflow::Clip
                    && l.overflow_y == Overflow::Clip =>
                {
                    taffy::Point {
                        x: taffy::Overflow::Clip,
                        y: taffy::Overflow::Clip,
                    }
                }
                true => taffy::Point {
                    x: taffy::Overflow::Hidden,
                    y: taffy::Overflow::Hidden,
                },
                false => Style::DEFAULT.overflow,
            },
            size: taffy::Size {
                width: size_w,
                height: size_h,
            },
            min_size: taffy::Size {
                width: limits[0],
                height: limit_h(&l.min_height),
            },
            max_size: taffy::Size {
                width: limits[1],
                height: limit_h(&l.max_height),
            },
            aspect_ratio: ratio.filter(|v| v.is_finite() && *v > 0.0),
            margin: taffy::Rect {
                top: lpa(m.top, w),
                right: lpa(m.right, w),
                bottom: lpa(m.bottom, w),
                left: lpa(m.left, w),
            },
            padding: taffy::Rect {
                top: lp(p.top, w),
                right: lp(p.right, w),
                bottom: lp(p.bottom, w),
                left: lp(p.left, w),
            },
            border: taffy::Rect {
                top: Lp::length(e.border[0]),
                right: Lp::length(e.border[1]),
                bottom: Lp::length(e.border[2]),
                left: Lp::length(e.border[3]),
            },
            align_self: align(r.align_self),
            justify_self: align(r.justify_self),
            flex_grow: finite(r.flex_grow),
            flex_shrink: finite(r.flex_shrink),
            ..Style::DEFAULT
        };
        if grid {
            s.grid_row = Line {
                start: placement(&r.grid_row_start),
                end: placement(&r.grid_row_end),
            };
            s.grid_column = Line {
                start: placement(&r.grid_column_start),
                end: placement(&r.grid_column_end),
            };
        } else {
            s.flex_basis = match &r.flex_basis {
                FlexBasis::Auto => Dimension::auto(),
                FlexBasis::Content => Dimension::content(),
                FlexBasis::Length(v) => match length(v, w) {
                    (true, v) => Dimension::percent(v.max(0.0)),
                    (false, v) => Dimension::length(v.max(0.0)),
                },
            };
        }
        s
    }

    /// A grid that `taffy` cannot number.
    fn huge(&self, items: &[u32]) -> bool {
        let span = |l: &GridLine| match l {
            GridLine::Span(n) | GridLine::SpanNamed(_, n) => (*n).min(MAX_LINE as u32),
            _ => 1,
        };
        let rows = |&c: &u32| {
            let r = &self.st(c).rare;
            span(&r.grid_row_start).max(span(&r.grid_row_end))
                + span(&r.grid_column_start).max(span(&r.grid_column_end))
        };
        items.len() as u32 > MAX_ROWS / 2
            || items.iter().map(rows).fold(0, u32::saturating_add) > MAX_ROWS
    }

    /// Lays out the content of a flex or grid container of width `w`.
    pub fn layout_flex(
        &mut self,
        id: u32,
        w: f32,
        h: Option<f32>,
        limits: (f32, f32),
        basis: f32,
        full: bool,
    ) -> Laid {
        let e = self.edges(id, basis);
        let cw = (w - e.x()).max(0.0);
        let ch = h.map(|h| (h - e.y()).max(0.0));
        for c in self.t.children(id).collect::<Vec<_>>() {
            if self.t.b(c).has(ABS) {
                let b = self.t.m(c);
                (b.x, b.y) = (e.left(), e.top());
            }
        }
        let list = self.flex_items(id);
        let grid = self.t.b(id).kind == Kind::Grid;
        if grid && self.huge(&list) {
            let mut fl = crate::flow::Flow::new(e.top());
            self.flow_inside(id, &mut fl, 0.0, e.left(), cw, ch, full);
            fl.settle();
            return Laid {
                h: fl.y + e.bottom(),
                first: fl.first,
                last: fl.last,
                ..Default::default()
            };
        }
        let mut style = self.container_style(id, Some(cw), ch, &e);
        if h.is_none() {
            style.min_size.height = Lpa::length(limits.0);
            if limits.1.is_finite() {
                style.max_size.height = Lpa::length(limits.1);
            }
        }
        let mut items = Items::default();
        for &c in &list {
            items.push(c, self.item_style(c, grid, Some(cw), ch));
        }
        if grid {
            settle_rows(&style, &mut items);
        }
        let input = LayoutInput {
            // Only this gives baselines.
            run_mode: RunMode::PerformLayout,
            sizing_mode: SizingMode::ContentSize,
            axis: RequestedAxis::Both,
            known_dimensions: taffy::Size {
                width: Some(w),
                height: h,
            },
            known_dimensions_are_definite: taffy::Size {
                width: true,
                height: true,
            },
            parent_size: taffy::Size {
                width: Some(basis),
                height: None,
            },
            available_space: taffy::Size {
                width: AvailableSpace::Definite(w),
                height: AvailableSpace::MaxContent,
            },
            vertical_margins_are_collapsible: Line {
                start: false,
                end: false,
            },
        };
        let dry = std::mem::replace(&mut self.dry, !full);
        let out = self.run_taffy(id, style, items, grid, input);
        self.dry = dry;
        if full {
            let cb = Cb { w: cw, h: ch };
            for c in list {
                self.offset_relative(c, cb);
            }
        }
        Laid {
            h: finite(out.size.height),
            first: out.baselines.first.map(finite),
            last: out.baselines.last.or(out.baselines.first).map(finite),
            ..Default::default()
        }
    }

    fn run_taffy(
        &mut self,
        id: u32,
        style: Style,
        items: Items,
        grid: bool,
        input: LayoutInput,
    ) -> LayoutOutput {
        self.probing += 1;
        let mut c = Container {
            engine: self,
            id,
            style,
            items,
        };
        let out = if grid {
            taffy::compute_grid_layout(&mut c, node(0), input)
        } else {
            taffy::compute_flexbox_layout(&mut c, node(0), input)
        };
        self.probing -= 1;
        out
    }

    /// Sizes an item, and with `PerformLayout` places what is inside.
    fn layout_item(&mut self, id: u32, input: &LayoutInput) -> LayoutOutput {
        let basis = input.parent_size.width.map(finite);
        let cb = Cb {
            w: basis.unwrap_or(0.0),
            h: input.parent_size.height.map(finite),
        };
        let own = input.sizing_mode == SizingMode::InherentSize;
        let e = self.edges(id, cb.w);
        let known = input.known_dimensions;
        let w = match known.width {
            Some(w) => w,
            None => {
                let m = self.margins(id, cb.w);
                let avail = match input.available_space.width {
                    AvailableSpace::Definite(v) => (finite(v) - m[1] - m[3]).max(0.0),
                    AvailableSpace::MinContent => 0.0,
                    AvailableSpace::MaxContent => 1e7,
                };
                let l = &self.st(id).layout;
                let w = match own {
                    true => self.width_value(id, &l.width, basis, avail, &e),
                    false => None,
                };
                if self.t.b(id).kind == Kind::Replaced {
                    let (rw, rh) = self.replaced_size(id, basis, cb.h, avail);
                    match known.height {
                        // The natural ratio carries over a given height.
                        Some(h) if w.is_none() && rh > e.y() => {
                            (finite(h) - e.y()).max(0.0) * (rw - e.x()) / (rh - e.y()) + e.x()
                        }
                        _ => rw,
                    }
                } else {
                    let turned = match w {
                        None if self.crosses(id) => {
                            self.turned_width(id, cb.h, known.height.map(finite), &e)
                        }
                        _ => None,
                    };
                    let w = w.or(turned).unwrap_or_else(|| {
                        let (min, max) = self.content_sizes(id);
                        max.min(avail.max(min))
                    });
                    match own {
                        true => self.clamp_width(id, w, basis, avail, &e),
                        false => w,
                    }
                }
            }
        };
        let w = finite(w).max(0.0);
        let place = input.run_mode == RunMode::PerformLayout;
        let full = place && !self.dry;
        if !place && input.axis == RequestedAxis::Horizontal {
            return output(w, 0.0, None, None);
        }
        self.natural = !own && known.height.is_none();
        let laid = self.layout_root(id, w, known.height.map(finite), cb, full);
        output(w, laid.h, laid.first, laid.last)
    }

    /// Intrinsic widths of a flex or grid container.
    pub fn flex_content_sizes(&mut self, id: u32) -> (f32, f32) {
        let e = self.edges(id, 0.0);
        if crate::build::turned_content(self.t.b(id), self.styles) {
            return self.turned_content_sizes(id, &e);
        }
        let list = self.flex_items(id);
        if self.t.b(id).kind == Kind::Grid {
            if self.huge(&list) {
                let mut out = (0.0f32, 0.0f32);
                for c in list {
                    let (a, z) = self.contribution(c);
                    out = (out.0.max(a), out.1.max(z));
                }
                return (out.0 + e.x(), out.1 + e.x());
            }
            self.tried += 1;
            let style = self.container_style(id, None, None, &e);
            let mut items = Items::default();
            for &c in &list {
                items.push(c, self.item_style(c, true, None, None));
            }
            let mut size = |space: AvailableSpace| {
                let input = LayoutInput {
                    run_mode: RunMode::ComputeSize,
                    sizing_mode: SizingMode::ContentSize,
                    axis: RequestedAxis::Horizontal,
                    available_space: taffy::Size {
                        width: space,
                        height: AvailableSpace::MaxContent,
                    },
                    ..LayoutInput::HIDDEN
                };
                self.run_taffy(id, style.clone(), items.clone(), true, input)
                    .size
                    .width
            };
            return (
                size(AvailableSpace::MinContent),
                size(AvailableSpace::MaxContent),
            );
        }
        let r = &self.st(id).rare;
        let row = matches!(
            r.flex_direction,
            FlexDirection::Row | FlexDirection::RowReverse
        );
        let gap = r.column_gap.to_px().map_or(0.0, finite);
        let gaps = gap * list.len().saturating_sub(1) as f32;
        let one_line = row && r.flex_wrap == FlexWrap::Nowrap;
        let align = r.align_items;
        // The height of the line, if it does not depend on the content.
        let line = self.heights(id, None, &e).0.filter(|_| one_line);
        let line = line.map(|h| (h - e.y()).max(0.0));
        let (mut widest, mut sum) = ((0.0f32, 0.0f32), (0.0f32, 0.0f32));
        for &c in &list {
            let (mut a, mut z) = self.contribution(c);
            if let Some(w) = line.and_then(|h| self.stretched_width(c, h, align)) {
                (a, z) = (w, w);
            }
            if self.t.b(c).has(CLIP) && self.st(c).layout.width == Dim::Auto {
                // Scroll containers can shrink to nothing.
                let k = self.st(c);
                if row && k.rare.flex_shrink > 0.0 && k.layout.min_width == Dim::Auto {
                    a = a.min(self.edges(c, 0.0).x());
                }
            }
            widest = (widest.0.max(a), widest.1.max(z));
            sum = (sum.0 + a, sum.1 + z);
        }
        let (min, max) = match (row, r.flex_wrap) {
            (false, _) => widest,
            (true, FlexWrap::Nowrap) => (sum.0 + gaps, sum.1 + gaps),
            (true, _) => (widest.0, sum.1 + gaps),
        };
        (min + e.x(), max + e.x())
    }

    /// The width with margins of an item with an `aspect-ratio` that is as high
    /// as its line.
    fn stretched_width(&mut self, id: u32, line: f32, align: Align) -> Option<f32> {
        let st = self.st(id);
        st.rare.aspect_ratio.ratio?;
        let own = match st.rare.align_self {
            Align::Auto => align,
            own => own,
        };
        let m = st.margin();
        let auto = |v: &LengthOrAuto| *v == LengthOrAuto::Auto;
        if !matches!(own, Align::Normal | Align::Stretch)
            || st.layout.height != Dim::Auto
            || auto(m.top)
            || auto(m.bottom)
        {
            return None;
        }
        let (m, e) = (self.margins(id, 0.0), self.edges(id, 0.0));
        let h = (line - m[0] - m[2]).max(e.y());
        Some(self.ratio_width(id, h, 0.0, 0.0, &e)? + m[1] + m[3])
    }

    /// `aspect-ratio` of a box that is not replaced: its height for a width.
    pub fn ratio_height(st: &ComputedStyle, w: f32, e: &Edges) -> Option<f32> {
        let q = st.rare.aspect_ratio.ratio?;
        if !(q.is_finite() && q > 0.0) {
            return None;
        }
        Some(match st.layout.box_sizing {
            BoxSizing::BorderBox => finite(w / q),
            BoxSizing::ContentBox => finite((w - e.x()).max(0.0) / q) + e.y(),
        })
    }
}

fn output(w: f32, h: f32, first: Option<f32>, last: Option<f32>) -> LayoutOutput {
    LayoutOutput::from_sizes_and_baselines(
        taffy::Size {
            width: w,
            height: h,
        },
        taffy::ScrollableOverflow::ZERO,
        Baselines { first, last },
    )
}
