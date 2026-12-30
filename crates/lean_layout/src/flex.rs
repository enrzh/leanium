//! Flex and grid containers. The placement algorithms come from `taffy`; this
//! module lends it the box tree for one container at a time and answers its
//! questions about the items with our own layout.

use std::rc::Rc;

use lean_style::{
    Align, BoxSizing, ComputedStyle, Direction, Display, FitTolerance, FlexBasis, FlexDirection,
    FlexWrap, GridLanesPack, GridLine, GridRepeat, GridTrack, LengthOrAuto, LengthPercentage,
    Size as Dim, TrackBreadth, TrackSize, Visibility, Within,
};
use taffy::{
    AlignContent, AlignItems, AlignmentSafety, AvailableSpace, Baselines, Dimension, GridPlacement,
    GridTemplateArea, GridTemplateAreas, GridTemplateComponent, GridTemplateRepetition, Layout,
    LayoutInput, LayoutOutput, Line, MaxTrackSizingFunction, MinMax, MinTrackSizingFunction,
    NodeId, RepetitionCount, RequestedAxis, RunMode, SizingMode, TrackSizingFunction,
};

use lean_sys::PageVec;

use crate::boxes::*;
use crate::engine::{finite, rare, Cb, Edges, Engine, Laid};
use crate::finish::scrolls;
use crate::legacy_box;
use crate::sized::{is_auto, waits, Waits};
use crate::subgrid::{
    may_stretch, mirror_align, mirrored, reverse_lines, reverse_tracks, reversed_tracks, Found,
    Ghost, Shared,
};
use crate::turn::Turn;

pub type Name = Rc<str>;
pub type Style = taffy::Style<Name>;
type Lp = taffy::LengthPercentage;
type Lpa = taffy::LengthPercentageAuto;

/// Line numbers and spans beyond this are cut off.
const MAX_LINE: i32 = 1000;
/// Grids with more rows than this are stacked instead.
const MAX_ROWS: u32 = 20_000;
/// `taffy` has no more explicit tracks than this, so further ones of a template
/// are not even handed over. It ends the process if there are 65,536 of them in
/// one repetition with names.
const MAX_TRACKS: usize = 10_000;
/// The most names of lines that an axis of a grid has, repetitions counted:
/// 20 for each line.
pub const MAX_NAMES: usize = 200_000;
/// Longer names, in bytes, are like none: `taffy` copies some for each grid.
pub const MAX_NAME: usize = 1_000;
/// The most areas of a grid.
pub const MAX_AREAS: usize = 2_000;
/// Half of what the tracks of all grids that are kept may take together, more
/// or less: see [`Container::keep`].
const MAX_KEPT: usize = if cfg!(test) { 400_000 } else { 4_000_000 };
/// The most tracks, and names of lines, of a grid together with all grids
/// around it. All of them are in memory while the innermost one is laid out,
/// with some 200 bytes each. A hundred grids in each other can have
/// [`MAX_TRACKS`]. Those further inside are laid out as if they were blocks.
const MAX_NESTED: usize = if cfg!(test) { 100_000 } else { 1_000_000 };
/// Grids with fewer tracks do not count: there are no more than 512 in each
/// other.
const FEW_TRACKS: usize = 1_000;
/// Some containers are laid out twice, the first time only for a size that the
/// second time needs. What is inside gets another size each time, so nothing
/// that is remembered helps, and the time doubles with each of them inside of
/// another. Further inside than this many they are laid out once.
pub const MAX_TWICE: u8 = 8;
/// Lines of more items than this are not balanced. `taffy` needs 4 bytes for
/// each item times each line, which are at most 36 MB then.
const MAX_BALANCED: usize = 3_000;
/// The same for the time that all containers of a page take together: the sum
/// of the squares of their items. Those with few do not count.
const MAX_BALANCING: usize = if cfg!(test) { 10_000_000 } else { 100_000_000 };
const FEW_BALANCED: usize = 100;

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

/// Boxes from here on are [`Ghost`]s.
pub const GHOSTS: u32 = NONE - (1 << 20);

/// Items with their styles. Neighbours are mostly alike, and a style takes
/// half a kilobyte, so equal ones in a row are stored once.
#[derive(Clone, Default)]
pub struct Items {
    /// Box, `NONE`, or `GHOSTS` and more, and index into `styles`.
    list: PageVec<(u32, u32)>,
    styles: Vec<Style>,
    ghosts: Vec<Ghost>,
}

/// Sizes of an item that are calculated from others.
#[derive(Default)]
struct Made {
    /// The flex basis.
    known: Option<f32>,
    /// What `auto` as the least width or height leads to.
    least: Option<f32>,
    least_h: Option<f32>,
    /// The width that its height leads to.
    by_ratio: Option<f32>,
    /// See `filled_sides`.
    filled: [bool; 2],
}

impl Items {
    pub fn push_ghost(&mut self, ghost: Ghost, style: Style) {
        if self.ghosts.len() < (NONE - GHOSTS) as usize {
            let id = GHOSTS + self.ghosts.len() as u32;
            self.ghosts.push(ghost);
            self.push(id, style);
        }
    }

    /// Changes the styles of single items.
    pub fn pin(&mut self, mut f: impl FnMut(usize, &mut Style)) {
        let mut new = Items::default();
        for (i, (id, s)) in self.iter().enumerate() {
            let mut s = s.clone();
            f(i, &mut s);
            new.push(id, s);
        }
        new.ghosts = std::mem::take(&mut self.ghosts);
        *self = new;
    }

    pub fn push(&mut self, id: u32, style: Style) {
        if self.styles.last() != Some(&style) {
            self.styles.push(style);
        }
        self.list.push((id, self.styles.len() as u32 - 1));
    }

    pub fn iter(&self) -> impl Iterator<Item = (u32, &Style)> {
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

/// Measure stretched items on the last line for Taffy, but place their
/// contents only once the shared edge and the remaining space are known.
struct Deferred {
    first: usize,
    row: bool,
    items: Vec<(u32, LayoutInput)>,
}

/// One container and its items, as `taffy` sees them. Node 0 is the
/// container, node `i + 1` is item `i`.
struct Container<'e, 'a> {
    engine: &'e mut Engine<'a>,
    /// The box of the container.
    id: u32,
    style: Style,
    items: &'e Items,
    /// Where the tracks go if somebody wants to know.
    found: Option<Found>,
    deferred: Option<&'e mut Deferred>,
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

    /// Keeps where the tracks are for boxes out of the flow and for scripts.
    /// If there are many grids, those with very many tracks and names are left
    /// out: 4,000 of them after 1,000 grids, 500 after 8,000, and all when there
    /// is no more room. Boxes out of the flow are placed there as if the
    /// container was no grid.
    fn keep(&mut self, weight: usize, tracks: Tracks) {
        let areas = self.style.grid_template_areas.as_ref();
        let weight = weight + areas.map_or(0, |a| a.areas.len() * 8);
        let t = &mut *self.engine.t;
        t.drop_tracks(self.id);
        let most = (MAX_KEPT / (1 + t.grids.len())).max(500);
        if weight <= most.min((2 * MAX_KEPT).saturating_sub(t.kept)) {
            t.kept += weight;
            t.grids.insert(self.id, (Rc::new(tracks), weight as u32));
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

    fn resolve_calc_value(&self, handle: taffy::CalcHandle, basis: f32) -> f32 {
        let bits = handle.to_bits();
        let id = (bits >> 6) as u32;
        let st = self.engine.st(id);
        let l = &st.layout;
        let size = match (bits >> 3) & 7 {
            CALC_WIDTH => &l.width,
            CALC_MIN => &l.min_width,
            CALC_MAX => &l.max_width,
            CALC_BASIS => match &st.rare.flex_basis {
                FlexBasis::Length(v) => return finite(v.resolve(basis)).max(0.0),
                _ => return 0.0,
            },
            _ => return 0.0,
        };
        let v = self.engine.length(size, Some(basis)).unwrap_or(0.0);
        if l.box_sizing == BoxSizing::ContentBox {
            let bars = crate::finish::gutter(self.engine.t, id, st);
            return (v - bars[1] - bars[3]).max(0.0);
        }
        v
    }

    fn set_unrounded_layout(&mut self, id: NodeId, layout: &Layout) {
        let Some(id) = usize::from(id)
            .checked_sub(1)
            .and_then(|i| self.items.id(i))
            .filter(|i| *i < GHOSTS)
        else {
            return;
        };
        let mut size = layout.size;
        let filled = self.engine.filled_sides(id);
        if filled != [false; 2] {
            // A grid takes the size that it asked for.
            let b = self.engine.t.b(id);
            size.width = if filled[0] { b.w } else { size.width };
            size.height = if filled[1] { b.h } else { size.height };
        }
        self.engine.set_size(id, finite(size.width), size.height);
        let b = self.engine.t.m(id);
        (b.x, b.y) = (finite(layout.location.x), finite(layout.location.y));
    }

    fn compute_child_layout(&mut self, id: NodeId, input: LayoutInput) -> LayoutOutput {
        let index = usize::from(id);
        let item = index.checked_sub(1).and_then(|i| self.items.id(i));
        match item {
            Some(NONE) => output(0.0, SPECK, None, None),
            Some(id) if id >= GHOSTS => {
                let g = self.items.ghosts[(id - GHOSTS) as usize];
                let w = match input.available_space.width {
                    AvailableSpace::MinContent => g.min,
                    AvailableSpace::MaxContent => g.max,
                    AvailableSpace::Definite(v) => finite(v).clamp(g.min, g.max.max(g.min)),
                };
                let known = input.known_dimensions;
                let (w, h) = (known.width.unwrap_or(w), known.height.unwrap_or(g.height));
                output(w, h, None, None)
            }
            Some(id) if input.run_mode != RunMode::PerformHiddenLayout => {
                if let Some(line) = &mut self.deferred {
                    // Taffy numbers the items from one.
                    if index > line.first && input.run_mode == RunMode::PerformLayout
                        && self.engine.t.b(id).first != NONE
                        && self.items.style(index - 1).is_some_and(|s| {
                            self.engine.stretch_candidate(id, line.row, s)
                        })
                    {
                        line.items.push((id, input));
                        let dry = std::mem::replace(&mut self.engine.dry, true);
                        self.engine.twice += 1;
                        let out = self.engine.layout_item(id, &input);
                        self.engine.twice -= 1;
                        self.engine.dry = dry;
                        return out;
                    }
                }
                let takes = self.engine.takes(id);
                if takes == [false; 2] {
                    return self.engine.layout_item(id, &input);
                }
                // The items of a subgrid ask for room themselves.
                let known = input.known_dimensions;
                let mut out = match (takes[0], known.width) {
                    (true, None) => output(0.0, 0.0, None, None),
                    _ => self.engine.layout_item(id, &input),
                };
                if takes[1] && known.height.is_none() {
                    out.size.height = 0.0;
                }
                out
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
    fn set_detailed_grid_info(&mut self, _: NodeId, mut info: taffy::DetailedGridInfo<Name>) {
        if let Some(found) = &mut self.found {
            *found = Found::grid(&info);
            return;
        }
        if !self.engine.dry {
            info.items = Vec::new();
            info.rows.positions.shrink_to_fit();
            info.columns.positions.shrink_to_fit();
            let weight = weight(&info.rows) + weight(&info.columns);
            self.keep(weight, Tracks::Grid(info));
        }
    }

    fn set_detailed_grid_lanes_info(
        &mut self,
        _: NodeId,
        mut info: taffy::DetailedGridLanesInfo<Name>,
    ) {
        if let Some(found) = &mut self.found {
            *found = Found::lanes(&info);
            return;
        }
        if !self.engine.dry {
            // Where the items are says which one is the last in a track.
            info.items.shrink_to_fit();
            info.tracks.positions.shrink_to_fit();
            self.keep(weight(&info.tracks), Tracks::Lanes(info));
        }
    }

    fn get_grid_container_style(&self, id: NodeId) -> &Style {
        self.style_of(id)
    }
    fn get_grid_child_style(&self, id: NodeId) -> &Style {
        self.style_of(id)
    }
}

/// Swaps left and right, and top and bottom.
fn swap_sides(v: &mut [f32; 4], [x, y]: [bool; 2]) {
    if x {
        v.swap(1, 3);
    }
    if y {
        v.swap(0, 2);
    }
}

const CALC_WIDTH: u64 = 1;
const CALC_MIN: u64 = 2;
const CALC_MAX: u64 = 3;
const CALC_BASIS: u64 = 4;

/// Keep percentage calculations on item sizes until the grid area or flex
/// main size is definite. The low three bits belong to Taffy. The next three
/// select the property on the box (see `resolve_calc_value`).
fn calculation(id: u32, property: u64) -> taffy::CalcHandle {
    taffy::CalcHandle::from_bits((u64::from(id) << 6) | (property << 3))
}

/// For lengths whose percentage basis is the container.
fn length(l: &LengthPercentage, basis: Option<f32>) -> (bool, f32) {
    match l {
        LengthPercentage::Percent(p) => (true, finite(*p)),
        l => (false, finite(l.resolve(basis.unwrap_or(0.0)))),
    }
}

/// For paddings and gaps, which are never negative, whatever is calculated.
fn lp(l: &LengthPercentage, basis: Option<f32>) -> Lp {
    match length(l, basis) {
        (true, v) => Lp::percent(v.max(0.0)),
        (false, v) => Lp::length(v.max(0.0)),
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

/// `left` and `right` as `start` or `end`, by whether that is where the axis
/// starts.
fn side(a: Align, left: bool, right: bool) -> Align {
    let (to, safe) = a.safety();
    let start = match to {
        Align::Left => left,
        Align::Right => right,
        _ => return a,
    };
    match (start, safe) {
        (true, false) => Align::Start,
        (true, true) => Align::SafeStart,
        (false, false) => Align::End,
        (false, true) => Align::SafeEnd,
    }
}

pub fn items(a: Align) -> AlignItems {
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

/// The most tracks and names that a template can have.
fn most_tracks(list: &[GridTrack]) -> usize {
    let (mut tracks, mut names) = (0usize, 0usize);
    for t in list {
        match t {
            GridTrack::Size(_) => tracks += 1,
            GridTrack::LineNames(n) => names += n.len(),
            // It has those of the grid around, which can be as many.
            GridTrack::Subgrid => tracks += MAX_TRACKS,
            GridTrack::Repeat(count, l) => {
                let (mut sizes, mut named) = (0usize, 0usize);
                for t in l.iter() {
                    match t {
                        GridTrack::Size(_) => sizes += 1,
                        GridTrack::LineNames(n) => named += n.len(),
                        _ => {}
                    }
                }
                let times = match count {
                    GridRepeat::Count(n) => (*n).min(MAX_LINE as u16) as usize,
                    _ => MAX_TRACKS / sizes.max(1) + 1,
                };
                tracks += sizes * times;
                names += named * times;
            }
        }
    }
    // A name takes about an eighth of what a track does.
    tracks.min(MAX_TRACKS) + names.min(MAX_NAMES) / 8
}

/// Adds names to those of a line, as long as there are some `left`. A line has
/// a name once, however often it is written: `taffy` would count each.
pub fn add_names(line: &mut Vec<Name>, new: &[Name], left: &mut usize) {
    if new.is_empty() {
        return;
    }
    let mut has: std::collections::HashSet<Name> = line.iter().cloned().collect();
    for n in new.iter().filter(|n| n.len() <= MAX_NAME) {
        if *left == 0 {
            break;
        }
        if has.insert(n.clone()) {
            line.push(n.clone());
            *left -= 1;
        }
    }
}

/// Leaves `most` names of lines, the first ones. Returns how many there are.
pub fn cut_names(lines: &mut [Vec<Name>], most: usize) -> usize {
    let mut left = most;
    for l in lines {
        if l.len() > left {
            l.truncate(left);
            l.shrink_to_fit();
        }
        left -= l.len();
    }
    most - left
}

/// About how many words of memory it takes to keep the tracks of an axis.
fn weight(t: &taffy::DetailedGridTracksInfo<Name>) -> usize {
    let names = t.iter_line_names().flatten();
    t.positions.len() + names.map(|n| 4 + n.len() / 8).sum::<usize>()
}

/// Tracks of a template and the names of the lines around them.
fn template(
    list: &[GridTrack],
    basis: Option<f32>,
) -> (Vec<GridTemplateComponent<Name>>, Vec<Vec<Name>>) {
    let (mut tracks, mut names) = (Vec::new(), vec![Vec::new()]);
    let mut named = false;
    // So many more tracks matter, and so many names.
    let (mut room, mut left) = (MAX_TRACKS, MAX_NAMES);
    for t in list {
        match t {
            GridTrack::LineNames(n) => {
                named = true;
                if let Some(last) = names.last_mut() {
                    add_names(last, n, &mut left);
                }
                continue;
            }
            // Of a box whose parent is no grid; it is like `none`.
            GridTrack::Subgrid => return (Vec::new(), Vec::new()),
            _ if room == 0 => break,
            GridTrack::Size(s) => {
                room -= 1;
                tracks.push(GridTemplateComponent::Single(track(s, basis)));
            }
            GridTrack::Repeat(count, list) => {
                let mut sizes = Vec::new();
                let mut line_names = vec![Vec::new()];
                for t in list.iter() {
                    match t {
                        // The names in front of it are those of the last line.
                        GridTrack::Size(_) if sizes.len() == room => break,
                        GridTrack::Size(s) => {
                            sizes.push(track(s, basis));
                            line_names.push(Vec::new());
                        }
                        GridTrack::LineNames(n) => {
                            if let Some(last) = line_names.last_mut() {
                                add_names(last, n, &mut { MAX_NAMES });
                            }
                        }
                        GridTrack::Repeat(..) | GridTrack::Subgrid => {}
                    }
                }
                if sizes.is_empty() {
                    continue;
                }
                // The most and the least number of repetitions.
                let most = room.div_ceil(sizes.len());
                let (count, most, least) = match count {
                    GridRepeat::Count(n) => {
                        let n = (*n).clamp(1, most.min(MAX_LINE as usize) as u16);
                        (RepetitionCount::Count(n), usize::from(n), usize::from(n))
                    }
                    GridRepeat::AutoFill => (RepetitionCount::AutoFill, most, 1),
                    GridRepeat::AutoFit => (RepetitionCount::AutoFit, most, 1),
                };
                room = room.saturating_sub(sizes.len() * least);
                left -= cut_names(&mut line_names, left / most) * most;
                named |= line_names.iter().any(|n| !n.is_empty());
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

/// Whether flexible rows do not even fill the height once.
fn thin_rows(st: &ComputedStyle) -> bool {
    fn sum(list: &[GridTrack]) -> f32 {
        let part = |t: &GridTrack| match t {
            GridTrack::Size(TrackSize::Breadth(TrackBreadth::Fr(v)))
            | GridTrack::Size(TrackSize::MinMax(_, TrackBreadth::Fr(v))) => *v,
            GridTrack::Repeat(GridRepeat::Count(n), l) => sum(l) * f32::from(*n),
            _ => 0.0,
        };
        list.iter().map(part).sum()
    }
    let v = sum(&st.rare.grid_template_rows);
    v > 0.0 && v < 1.0
}

/// Whether as many tracks are repeated as there is room for.
pub fn repeats(list: &[GridTrack]) -> bool {
    let auto = |t: &GridTrack| {
        matches!(
            t,
            GridTrack::Repeat(GridRepeat::AutoFill | GridRepeat::AutoFit, _)
        )
    };
    list.iter().any(auto)
}

/// A size without the keywords for sizes of the content.
fn plain(s: &Dim) -> Dim {
    match s {
        Dim::Length(_) if s.within().is_none() && s.calc_size().is_none() => s.clone(),
        _ => Dim::Auto,
    }
}

/// Tracks that refer to a size that is not known behave as `auto`, which
/// `taffy` only half does. Those that are repeated as often as there is room
/// for refer to the least size, if there is one, which decides how often;
/// without any limit it is once.
fn open_tracks(
    list: &mut [GridTemplateComponent<Name>],
    auto: &mut [TrackSizingFunction],
    least: f32,
    limited: bool,
) {
    let part = |p: f32| p * least;
    let open = |t: &mut TrackSizingFunction, repeated: bool| {
        if repeated && least > 0.0 {
            if t.min.uses_percentage() {
                t.min = MinTrackSizingFunction::length(part(t.min.into_raw().value()));
            }
            if t.max.uses_percentage() && !t.max.is_intrinsic() {
                t.max = MaxTrackSizingFunction::length(part(t.max.into_raw().value()));
            }
        }
        if t.min.uses_percentage() {
            t.min = MinTrackSizingFunction::auto();
        }
        if t.max.uses_percentage() {
            t.max = match t.max.is_intrinsic() {
                true => MaxTrackSizingFunction::max_content(),
                false => MaxTrackSizingFunction::auto(),
            };
        }
    };
    let relative = |t: &GridTemplateComponent<Name>| match t {
        GridTemplateComponent::Single(t) => t.min.uses_percentage() || t.max.uses_percentage(),
        GridTemplateComponent::Repeat(_) => false,
    };
    let once = !limited && least <= 0.0 && list.iter().any(relative);
    for t in list {
        match t {
            GridTemplateComponent::Single(t) => open(t, false),
            GridTemplateComponent::Repeat(r) => {
                let fills = !matches!(r.count, RepetitionCount::Count(_));
                r.tracks.iter_mut().for_each(|t| open(t, fills));
                if fills && once {
                    // `taffy` has no use for it next to tracks without a size.
                    r.count = RepetitionCount::Count(1);
                }
            }
        }
    }
    auto.iter_mut().for_each(|t| open(t, false));
}

/// Whether rows of a grid or the gaps between them refer to its height.
fn parts_of_height(st: &ComputedStyle) -> bool {
    let part = |b: &TrackBreadth| matches!(b, TrackBreadth::Length(l) if l.has_percent());
    let size = |t: &TrackSize| match t {
        TrackSize::Breadth(b) => part(b),
        TrackSize::MinMax(a, b) => part(a) || part(b),
        TrackSize::FitContent(l) => l.has_percent(),
    };
    let track = |t: &GridTrack| match t {
        GridTrack::Size(t) => size(t),
        GridTrack::Repeat(_, l) => l.iter().any(|t| matches!(t, GridTrack::Size(t) if size(t))),
        _ => false,
    };
    let r = &st.rare;
    r.grid_template_rows.iter().any(track)
        || r.grid_auto_rows.iter().any(size)
        || r.row_gap.has_percent()
}

fn any_size() -> GridTemplateComponent<Name> {
    GridTemplateComponent::Single(MinMax {
        min: MinTrackSizingFunction::auto(),
        max: MaxTrackSizingFunction::auto(),
    })
}

/// Tracks of known sizes.
pub fn template_of(sizes: &[f32]) -> Vec<GridTemplateComponent<Name>> {
    let fixed = |v: &f32| {
        GridTemplateComponent::Single(MinMax {
            min: MinTrackSizingFunction::length(*v),
            max: MaxTrackSizingFunction::length(*v),
        })
    };
    sizes.iter().map(fixed).collect()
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

struct LastLine {
    first: usize,
    start: f32,
    extent: f32,
    minimum: f64,
    free: f64,
}

impl<'a> Engine<'a> {
    /// In-flow children in `order`-modified order.
    pub fn flex_items(&self, id: u32) -> Vec<u32> {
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

    /// Whether an item of a flex container only leaves the height of its line.
    pub fn collapsed(&self, id: u32) -> bool {
        self.st(id).text.visibility == Visibility::Collapse
    }

    fn container_style(&self, id: u32, w: Option<f32>, h: Option<f32>, e: &Edges) -> Style {
        self.container_with(id, w, h, e, self.shared(id).map(|s| &**s))
    }

    /// Whether a container has more items than can be balanced. The answer
    /// stays the same.
    #[cold]
    fn many_items(&self, id: u32) -> bool {
        let items = self.t.children(id).filter(|&c| !self.t.b(c).has(ABS));
        let n = items.take(MAX_BALANCED + 1).count();
        if n <= FEW_BALANCED || n > MAX_BALANCED {
            return n > MAX_BALANCED;
        }
        let mut known = self.balanced.borrow_mut();
        let (all, used) = &mut *known;
        *all.entry(id).or_insert_with(|| {
            let many = *used + n * n > MAX_BALANCING;
            *used += if many { 0 } else { n * n };
            many
        })
    }

    /// The style of a container with tracks from outside.
    pub fn container_with(
        &self,
        id: u32,
        w: Option<f32>,
        h: Option<f32>,
        e: &Edges,
        shared: Option<&Shared>,
    ) -> Style {
        let st = self.st(id);
        let r = &st.rare;
        let [mx, my] = mirrored(st);
        let rtl = st.text.direction == Direction::Rtl;
        let px = |mut v: [f32; 4]| {
            swap_sides(&mut v, [mx, my]);
            taffy::Rect {
                top: Lp::length(v[0]),
                right: Lp::length(v[1]),
                bottom: Lp::length(v[2]),
                left: Lp::length(v[3]),
            }
        };
        let mut s = Style {
            padding: px(e.padding),
            border: px(e.border),
            direction: match st.text.direction {
                Direction::Ltr => taffy::Direction::Ltr,
                Direction::Rtl => taffy::Direction::Rtl,
            },
            align_items: items(mirror_align(legacy_box::align(st), my)),
            justify_items: items(mirror_align(r.justify_items, mx)),
            align_content: content(mirror_align(r.align_content, my)),
            justify_content: content(mirror_align(
                match self.t.b(id).kind != Kind::Grid
                    && matches!(
                        legacy_box::direction(st),
                        FlexDirection::Column | FlexDirection::ColumnReverse
                    ) {
                    // Columns only run to a side if lines are vertical.
                    true => {
                        let to = Turn::inside(st);
                        let left = to != Turn::RightLeft;
                        side(legacy_box::pack(st), left, !left || to == Turn::None)
                    }
                    false => side(legacy_box::pack(st), !rtl, rtl),
                },
                mx,
            )),
            gap: taffy::Size {
                width: lp(&r.column_gap, w),
                height: lp(&r.row_gap, h),
            },
            flex_direction: match legacy_box::direction(st) {
                FlexDirection::Row => taffy::FlexDirection::Row,
                FlexDirection::RowReverse => taffy::FlexDirection::RowReverse,
                FlexDirection::Column => taffy::FlexDirection::Column,
                FlexDirection::ColumnReverse => taffy::FlexDirection::ColumnReverse,
            },
            flex_wrap: match r.flex_wrap {
                FlexWrap::Nowrap => taffy::FlexWrap::NoWrap,
                FlexWrap::Wrap => taffy::FlexWrap::Wrap,
                FlexWrap::WrapReverse => taffy::FlexWrap::WrapReverse,
                FlexWrap::Balance if self.many_items(id) => taffy::FlexWrap::Wrap,
                FlexWrap::BalanceReverse if self.many_items(id) => taffy::FlexWrap::WrapReverse,
                FlexWrap::Balance => taffy::FlexWrap::Balance,
                FlexWrap::BalanceReverse => taffy::FlexWrap::BalanceReverse,
            },
            flex_line_count: r.flex_line_count,
            ..Style::DEFAULT
        };
        if self.t.b(id).kind == Kind::Grid {
            s.display = taffy::Display::Grid;
            let back = reversed_tracks(st);
            let (mut columns, mut rows) = (&*r.grid_template_columns, &*r.grid_template_rows);
            let turned;
            if let Some(axis) = back {
                let list = if axis == 0 { &mut columns } else { &mut rows };
                if !may_stretch(list) {
                    // Tracks that do not stretch are at the start, unless there
                    // are too many: then the first ones are what is seen.
                    let to = if axis == 0 {
                        &mut s.justify_content
                    } else {
                        &mut s.align_content
                    };
                    if *to == AlignContent::NORMAL {
                        *to = AlignContent::END.with_safety(AlignmentSafety::Safe);
                    }
                }
                turned = reverse_tracks(list);
                *list = &turned;
            }
            let (columns, names) = template(columns, w);
            (s.grid_template_columns, s.grid_template_column_names) = (columns, names);
            let (rows, names) = template(rows, h);
            (s.grid_template_rows, s.grid_template_row_names) = (rows, names);
            let auto = |l: &[TrackSize], basis| {
                let some = l.iter().take(MAX_TRACKS);
                some.map(|t| track(t, basis)).collect()
            };
            s.grid_auto_columns = auto(&r.grid_auto_columns, w);
            s.grid_auto_rows = auto(&r.grid_auto_rows, h);
            s.grid_auto_flow = match (r.grid_auto_flow.column, r.grid_auto_flow.dense) {
                (false, false) => taffy::GridAutoFlow::Row,
                (false, true) => taffy::GridAutoFlow::RowDense,
                (true, false) => taffy::GridAutoFlow::Column,
                (true, true) => taffy::GridAutoFlow::ColumnDense,
            };
            if st.layout.display == Display::GridLanes
                || st.layout.display == Display::InlineGridLanes
            {
                s.display = taffy::Display::GridLanes;
                s.grid_lanes_direction = match crate::subgrid::lanes_are_rows(st) {
                    true => taffy::GridLanesDirection::Row,
                    false => taffy::GridLanesDirection::Column,
                };
                s.grid_auto_flow = match r.grid_lanes_pack {
                    GridLanesPack::Normal => taffy::GridAutoFlow::Row,
                    GridLanesPack::Dense => taffy::GridAutoFlow::RowDense,
                };
                s.fit_tolerance = match &r.fit_tolerance {
                    FitTolerance::Normal => taffy::FitTolerance::length(st.text.font_size),
                    FitTolerance::Infinite => taffy::FitTolerance::INFINITE,
                    FitTolerance::Length(v) => taffy::FitTolerance(lp(v, w)),
                };
            }
            let cut = |v: u32| v.min(MAX_LINE as u32) as u16;
            s.grid_template_areas = r.grid_template_areas.as_ref().map(|a| GridTemplateAreas {
                areas: a
                    .areas
                    .iter()
                    .filter(|k| k.name.len() <= MAX_NAME)
                    .take(MAX_AREAS)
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
            if let (Some(axis), Some(a)) = (back, &mut s.grid_template_areas) {
                let last = 2 + if axis == 0 {
                    a.column_count
                } else {
                    a.row_count
                };
                for k in &mut a.areas {
                    if axis == 0 {
                        (k.column_start, k.column_end) =
                            (last - k.column_end, last - k.column_start);
                    } else {
                        (k.row_start, k.row_end) = (last - k.row_end, last - k.row_start);
                    }
                }
            }
            if let Some(shared) = shared {
                if let Some(a) = &mut s.grid_template_areas {
                    // No more than there are tracks.
                    let count = |l: &Option<crate::subgrid::Lines>| {
                        l.as_ref().map_or(u16::MAX - 1, |l| l.sizes.len() as u16)
                    };
                    let (columns, rows) = (count(&shared.columns), count(&shared.rows));
                    a.column_count = a.column_count.min(columns);
                    a.row_count = a.row_count.min(rows);
                    for a in &mut a.areas {
                        a.column_start = a.column_start.min(columns + 1);
                        a.column_end = a.column_end.min(columns + 1);
                        a.row_start = a.row_start.min(rows + 1);
                        a.row_end = a.row_end.min(rows + 1);
                    }
                }
                if let Some(l) = &shared.columns {
                    s.grid_template_columns = template_of(&l.sizes);
                    s.grid_template_column_names = l.names.clone();
                    s.grid_auto_columns = Vec::new();
                    s.gap.width = Lp::length(l.gap);
                    s.justify_content = AlignContent::START;
                }
                if let Some(l) = &shared.rows {
                    s.grid_template_rows = match self.loose {
                        // As high as its items.
                        true => l.sizes.iter().map(|_| any_size()).collect(),
                        false => template_of(&l.sizes),
                    };
                    s.grid_template_row_names = l.names.clone();
                    s.grid_auto_rows = Vec::new();
                    s.gap.height = Lp::length(l.gap);
                    s.align_content = AlignContent::START;
                }
            }
        } else {
            s.display = taffy::Display::Flex;
        }
        s
    }

    /// Whether an item starts at the left or top along an axis of its
    /// container, which may have other lines than it.
    pub fn starts_first(&self, id: u32, axis: usize) -> bool {
        let st = self.st(id);
        let ltr = st.text.direction == Direction::Ltr;
        let (around, inside) = (Turn::around(st), Turn::inside(st));
        if (around, inside) == (Turn::None, Turn::None) {
            return axis == 1 || ltr;
        }
        let m = around.back().concat(&inside.matrix());
        match (axis, around.crosses(inside)) {
            (0, false) => (m.a > 0.0) == ltr,
            (0, true) => m.c > 0.0,
            (_, false) => m.d > 0.0,
            (_, true) => (m.b > 0.0) == ltr,
        }
    }

    /// Whether the item starts at its own size and cannot grow past it.
    fn fixed_basis(&self, id: u32) -> bool {
        let parent = self.t.b(id).parent;
        let st = self.st(id);
        if parent != NONE && legacy_box::legacy(self.st(parent)) {
            return st.extra().box_flex == 0.0;
        }
        st.rare.flex_grow == 0.0 && matches!(st.rare.flex_basis, FlexBasis::Auto)
    }

    /// `justify-self` and `align-self`, with the sides that are not those of the
    /// container as `start` or `end`.
    fn own_sides(&self, id: u32, grid: bool) -> [Align; 2] {
        let r = &self.st(id).rare;
        let mut out = [r.justify_self, r.align_self];
        let p = match self.t.b(id).parent {
            NONE => return out,
            p => self.st(p),
        };
        if legacy_box::legacy(p) {
            return [Align::Auto, Align::Auto];
        }
        let from = [p.rare.justify_items, p.rare.align_items];
        let column = !grid
            && matches!(
                p.rare.flex_direction,
                FlexDirection::Column | FlexDirection::ColumnReverse
            );
        for (k, a) in out.iter_mut().enumerate() {
            let special = |a: Align| {
                let (a, safe) = a.safety();
                let odd = matches!(
                    a,
                    Align::Left | Align::Right | Align::SelfStart | Align::SelfEnd
                );
                odd.then_some((a, safe))
            };
            let used = if *a == Align::Auto { from[k] } else { *a };
            let Some((to, safe)) = special(used) else {
                continue;
            };
            let axis = if column { 0 } else { k };
            let rtl = axis == 0 && p.text.direction == Direction::Rtl;
            let start = match to {
                Align::Left => !rtl,
                Align::Right => rtl || axis == 1,
                to => (self.starts_first(id, axis) != rtl) == (to == Align::SelfStart),
            };
            *a = match (start, safe) {
                (true, false) => Align::Start,
                (true, true) => Align::SafeStart,
                (false, false) => Align::End,
                (false, true) => Align::SafeEnd,
            };
        }
        out
    }

    pub fn item_style(&mut self, id: u32, grid: bool, w: Option<f32>, h: Option<f32>) -> Style {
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
        let functions = [
            &l.width,
            &l.height,
            &l.min_width,
            &l.min_height,
            &l.max_width,
            &l.max_height,
        ];
        let outside = match functions.iter().any(|s| {
            matches!(s, Dim::FitContent) || s.within().is_some() || s.calc_size().is_some()
        }) || matches!(r.flex_basis, FlexBasis::Size(_))
        {
            true => self.margins(id, w.unwrap_or(0.0)),
            false => [0.0; 4],
        };
        let row = self.lies(b.parent);
        let crosses = self.crosses(id);
        // Nothing of this is asked if no size has a `calc-size()`.
        let made = match self.rare(id) & rare::CALCULATED != 0 {
            true => self.made_sizes(id, grid, (w, h), outside, &e),
            false => Made::default(),
        };
        let Made {
            known,
            least,
            least_h,
            by_ratio,
            filled: filled_sides,
        } = made;
        let grown = match r.aspect_ratio.ratio.is_some() {
            true => self.grown_by_content(id, grid, (w, h), &e),
            false => None,
        };
        let mut keyword = |s: &Dim| -> Option<f32> {
            let v = match s {
                s if by_ratio.is_some() && std::ptr::eq(s, &l.width) => by_ratio?,
                Dim::Length(_) if s.calc_size().is_some() => {
                    let max = self.content_sizes(id).1;
                    let room = w.map_or(max, |w| w - outside[1] - outside[3]);
                    let across = (grid || !row) && self.fills_line(id, grid);
                    let avail = match waits(s, w.is_some()) {
                        Some(Waits::Auto) if row && !grid => max,
                        Some(Waits::Auto) if !across => max.min(room),
                        _ => room,
                    };
                    self.width_value(id, s, w, avail, &e)?
                }
                Dim::MinContent => self.content_sizes(id).0,
                Dim::MaxContent => self.content_sizes(id).1,
                Dim::Length(_) => match s.within()?.0 {
                    Within::FitContent => self.width_value(id, s, w, 0.0, &e)?,
                    Within::Stretch => return None,
                },
                Dim::FitContent => {
                    let (min, max) = self.content_sizes(id);
                    let room = w.map(|w| w - outside[1] - outside[3]);
                    max.min(room.unwrap_or(max).max(min))
                }
                _ => return None,
            };
            Some(if content_box { (v - e.x()).max(0.0) } else { v })
        };
        // `stretch()` for the size with these margins.
        let filled = |s: &Dim, b: Option<f32>, m: f32, e: f32| {
            let (Within::Stretch, v) = s.within()? else {
                return None;
            };
            let v = finite(v.to_px().or(b.map(|b| v.resolve(b)))?).max(0.0) - m;
            Some(if content_box {
                (v - e).max(0.0)
            } else {
                v.max(e)
            })
        };
        let mut width = |s: &Dim| match s {
            s if s.calc_size().is_some() => keyword(s).map_or(Dimension::auto(), Dimension::length),
            s if s.within().is_some() => filled(s, w, outside[1] + outside[3], e.x())
                .or_else(|| keyword(s))
                .map_or(Dimension::auto(), Dimension::length),
            Dim::Length(v) => match length(v, w) {
                (true, v) => Dimension::percent(v.max(0.0)),
                (false, v) => Dimension::length((v - bars[1] - bars[3]).max(0.0)),
            },
            Dim::Stretch => Dimension::stretch(),
            s => keyword(s).map_or(Dimension::auto(), Dimension::length),
        };
        let deferred = |s: &Dim| {
            matches!(s, Dim::Length(LengthPercentage::Calc(_)))
                && s.calc_size().is_none()
                && s.within().is_none()
        };
        let size_w = match filled_sides[0] {
            false if deferred(&l.width) => Dimension::calc(calculation(id, CALC_WIDTH)),
            true => Dimension::auto(),
            false => width(&l.width),
        };
        let basis = match &r.flex_basis {
            _ if known.is_some() => known.map(Dimension::length),
            FlexBasis::Size(_) if row && !grid && crosses => Some(Dimension::content()),
            FlexBasis::Size(s) if row && !grid => Some(match &**s {
                Dim::Stretch => w.map_or(Dimension::content(), |w| {
                    let v = w - outside[1] - outside[3];
                    Dimension::length(if content_box { v - e.x() } else { v }.max(0.0))
                }),
                s => width(s),
            }),
            _ => None,
        };
        let limit = |d: Dimension, s: &Dim| match (s, d.into_option()) {
            (Dim::Length(LengthPercentage::Percent(p)), _) => Lpa::percent(p.max(0.0)),
            (_, Some(v)) => Lpa::length(v),
            _ => Lpa::auto(),
        };
        let limits =
            [(&l.min_width, CALC_MIN), (&l.max_width, CALC_MAX)].map(|(s, property)| match s {
                s if waits(s, w.is_some()) == Some(Waits::Auto) => least
                    .filter(|_| property == CALC_MIN)
                    .map_or(Lpa::auto(), Lpa::length),
                Dim::Auto | Dim::None | Dim::Stretch => Lpa::auto(),
                s if deferred(s) => Lpa::calc(calculation(id, property)),
                s => limit(width(s), s),
            });
        let mut limits = limits;
        if b.kind == Kind::Table && !grid && row {
            // Columns do not get narrower than their content.
            let least = self.content_sizes(id).0;
            let own = self.length(&l.min_width, w).unwrap_or(0.0);
            let inner = if content_box { least - e.x() } else { least };
            limits[0] = Lpa::length(own.max(inner).max(0.0));
        }
        let height = |s: &Dim| match s {
            s if s.calc_size().is_some() => {
                let v = match self.length(s, h) {
                    Some(v) => Some(v - bars[0] - bars[2]),
                    None if waits(s, h.is_some()) == Some(Waits::Stretch) => h.map(|v| {
                        let v = (v - outside[0] - outside[2]).max(e.y());
                        let v = self.sized(id, s, v, h, &e, 1);
                        if content_box {
                            v - e.y()
                        } else {
                            v
                        }
                    }),
                    None => None,
                };
                v.map(|v| (false, v.max(0.0)))
            }
            s if s.within().is_some() => {
                filled(s, h, outside[0] + outside[2], e.y()).map(|v| (false, v))
            }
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
            // The calculation is for what this stands for: `layout_item`.
            _ if filled_sides[1] => Dimension::auto(),
            Some((true, v)) => Dimension::percent(v),
            Some((false, v)) => Dimension::length(v),
            None => match &l.height {
                Dim::Stretch => Dimension::stretch(),
                Dim::MinContent | Dim::MaxContent | Dim::FitContent => Dimension::max_content(),
                s if s.calc_size().is_some() => Dimension::max_content(),
                _ => Dimension::auto(),
            },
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
        let (size_w, size_h) = match grown {
            Some((0, v)) => (Dimension::length(v), size_h),
            Some((_, v)) => (size_w, Dimension::length(v)),
            None => (size_w, size_h),
        };
        // Limits of one size say nothing about the other if that is given.
        let given = |d: &Dimension| d.into_option().is_some();
        let both = given(&size_w) && given(&size_h);
        // Nor does it have a ratio if it is told to fill its area.
        let fills = grid && ratio.is_some() && b.parent != NONE && {
            let p = &self.st(b.parent).rare;
            let to = |own: Align, all: Align| if own == Align::Auto { all } else { own };
            to(r.justify_self, p.justify_items) == Align::Stretch
                && to(r.align_self, p.align_items) == Align::Stretch
                && is_auto(&l.width)
                && is_auto(&l.height)
                && ![m.top, m.right, m.bottom, m.left].contains(&&LengthOrAuto::Auto)
        };
        let ratio = ratio.filter(|_| !both && !fills);
        let align = |a: Align| (a != Align::Auto).then(|| items(a));
        let [justify, own] = self.own_sides(id, grid);
        // In a flex column, clipping a control does not zero its automatic
        // minimum height (CSS Flexbox §4.5).
        let field = (b.kind == Kind::Control && (grid || row))
            || (b.kind == Kind::Replaced && natural.is_none());
        let mut s = Style {
            item_is_table: b.kind == Kind::Table,
            item_is_replaced: b.kind == Kind::Replaced,
            box_sizing: match content_box {
                true => taffy::BoxSizing::ContentBox,
                false => taffy::BoxSizing::BorderBox,
            },
            overflow: match b.has(CLIP) {
                // Paint containment and overflow:clip preserve the automatic
                // minimum.
                true if !field && !scrolls(st) => taffy::Point {
                    x: taffy::Overflow::Clip,
                    y: taffy::Overflow::Clip,
                },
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
                height: least_h.map_or_else(|| limit_h(&l.min_height), Lpa::length),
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
            align_self: align(own),
            justify_self: align(justify),
            flex_grow: finite(r.flex_grow),
            flex_shrink: finite(r.flex_shrink),
            ..Style::DEFAULT
        };
        // CSS Sizing 4 §5.3: max-height must not transfer a maximum
        // smaller than a definite preferred width. When the item cannot
        // grow past that width, give Taffy the width as the missing limit.
        // Keep percentages relative to the eventual area.
        if s.aspect_ratio.is_some()
            && s.size.height.is_auto()
            && !s.max_size.height.is_auto()
            && s.max_size.width.is_auto()
            && (grid || !row || self.fixed_basis(id))
            && matches!(l.width, Dim::Length(_))
        {
            s.max_size.width = if deferred(&l.width) {
                Lpa::calc(calculation(id, CALC_WIDTH))
            } else {
                limit(size_w, &l.width)
            };
        }
        // The limits are for what the calculation leads to.
        if filled_sides[0] {
            (s.min_size.width, s.max_size.width) = (Lpa::auto(), Lpa::auto());
        }
        if filled_sides[1] {
            (s.min_size.height, s.max_size.height) = (Lpa::auto(), Lpa::auto());
        }
        if grid {
            let [mx, my] = match b.parent {
                NONE => [false; 2],
                p => mirrored(self.st(p)),
            };
            if mx {
                std::mem::swap(&mut s.margin.left, &mut s.margin.right);
                s.justify_self = align(mirror_align(justify, true));
            }
            if my {
                std::mem::swap(&mut s.margin.top, &mut s.margin.bottom);
                s.align_self = align(mirror_align(own, true));
            }
            // Such margins take the room there is; an item that is too large
            // sticks out at the end.
            if s.margin.left.is_auto() || s.margin.right.is_auto() {
                s.justify_self = Some(AlignItems::START);
            }
            if s.margin.top.is_auto() || s.margin.bottom.is_auto() {
                s.align_self = Some(AlignItems::START);
            }
            s.grid_row = Line {
                start: placement(&r.grid_row_start),
                end: placement(&r.grid_row_end),
            };
            s.grid_column = Line {
                start: placement(&r.grid_column_start),
                end: placement(&r.grid_column_end),
            };
            if mx || my {
                match reversed_tracks(self.st(b.parent)) {
                    Some(0) => s.grid_column = reverse_lines(s.grid_column),
                    Some(_) => s.grid_row = reverse_lines(s.grid_row),
                    None => {}
                }
            }
        } else {
            if b.parent != NONE && legacy_box::legacy(self.st(b.parent)) {
                let factor = finite(st.extra().box_flex);
                s.flex_grow = factor;
                s.flex_shrink = factor;
                s.flex_basis = Dimension::auto();
                return s;
            }
            s.flex_basis = match &r.flex_basis {
                FlexBasis::Auto => known.map_or(Dimension::auto(), Dimension::length),
                FlexBasis::Content => Dimension::content(),
                FlexBasis::Size(s) => match basis {
                    Some(b) if !b.is_auto() => b,
                    _ => match height(s) {
                        Some((_, v)) => Dimension::length(v),
                        None => Dimension::content(),
                    },
                },
                FlexBasis::Length(LengthPercentage::Calc(_)) => {
                    Dimension::calc(calculation(id, CALC_BASIS))
                }
                FlexBasis::Length(v) => match length(v, w) {
                    (true, v) => Dimension::percent(v.max(0.0)),
                    (false, v) => Dimension::length(v.max(0.0)),
                },
            };
        }
        s
    }

    /// What the `calc-size()` in the sizes of an item lead to.
    #[cold]
    fn made_sizes(
        &mut self,
        id: u32,
        grid: bool,
        (w, h): (Option<f32>, Option<f32>),
        outside: [f32; 4],
        e: &Edges,
    ) -> Made {
        let st = self.st(id);
        let b = *self.t.b(id);
        let (l, r) = (&*st.layout, &*st.rare);
        let content_box = l.box_sizing == BoxSizing::ContentBox;
        let row = self.lies(b.parent);
        let crosses = self.crosses(id);
        let known = match &r.flex_basis {
            FlexBasis::Size(s) if !grid && s.calc_size().is_some() => {
                let v = self.calculated_basis(id, s, (w, h), outside, e);
                Some(
                    if content_box {
                        v - if row { e.x() } else { e.y() }
                    } else {
                        v
                    }
                    .max(0.0),
                )
            }
            // What the height says, which only the content can tell.
            FlexBasis::Auto if !row && !grid && waits(&l.height, h.is_some()).is_some() => {
                let own = Dim::Auto;
                let v = self.calculated_basis(id, &own, (w, h), outside, e);
                Some(if content_box { v - e.y() } else { v }.max(0.0))
            }
            _ => None,
        };
        let least = match crosses || waits(&l.min_width, w.is_some()) != Some(Waits::Auto) {
            true => None,
            false => {
                let own = match (row || grid) && !scrolls(st) {
                    true => self.least_width(id, w, e),
                    false => e.x(),
                };
                let v = self.sized(id, &l.min_width, own, w, e, 0);
                Some(if content_box { v - e.x() } else { v }.max(0.0))
            }
        };
        let least_h = match waits(&l.min_height, h.is_some()) == Some(Waits::Auto) {
            false => None,
            true => {
                let own = match !row && !grid && !scrolls(st) {
                    true => {
                        let v = self.natural_height(id, w, h, outside, e);
                        self.heights(id, h, e).0.map_or(v, |own| own.min(v))
                    }
                    false => e.y(),
                };
                let v = self.sized(id, &l.min_height, own, h, e, 1);
                Some(if content_box { v - e.y() } else { v }.max(0.0))
            }
        };
        let by_ratio = match is_auto(&l.width) && l.width.calc_size().is_some() {
            true => self.width_of_height(id, grid, w, h, e),
            false => None,
        };
        Made {
            known,
            least,
            least_h,
            by_ratio,
            filled: self.filled_sides(id),
        }
    }

    /// The size of an item that its content makes larger than its ratio does
    /// (CSS Sizing 4 section 5.1.2), as its style would have it: the width if
    /// the side is 0 and the height if it is 1. `taffy` only takes the ratio.
    #[cold]
    fn grown_by_content(
        &mut self,
        id: u32,
        grid: bool,
        (w, h): (Option<f32>, Option<f32>),
        e: &Edges,
    ) -> Option<(usize, f32)> {
        let (st, b) = (self.st(id), *self.t.b(id));
        let (l, r) = (&*st.layout, &*st.rare);
        let q = r.aspect_ratio.ratio?;
        if !(q.is_finite() && q > 0.0)
            || b.has(BUTTON)
            || scrolls(st)
            || !matches!(b.kind, Kind::Block | Kind::Flex | Kind::Grid)
            || self.crosses(id)
        {
            return None;
        }
        let inner = |v: f32, edges: f32| match l.box_sizing {
            BoxSizing::ContentBox => (v - edges).max(0.0),
            BoxSizing::BorderBox => v,
        };
        let given = |s: &Dim| {
            matches!(s, Dim::Length(_)) && s.within().is_none() && s.calc_size().is_none()
        };
        let open = |s: &Dim, least: &Dim| *s == Dim::Auto && *least == Dim::Auto;
        let row = self.lies(b.parent);
        // Along the line `taffy` keeps items from getting too small. What has
        // another width there later has another height, too.
        let stays = grid || row && self.fixed_basis(id);
        if stays && given(&l.width) && open(&l.height, &l.min_height) {
            let wide = self.width_value(id, &l.width, w, 0.0, e)?;
            let wide = self.clamp_width(id, wide, w, 0.0, e);
            let least = Self::ratio_height(st, wide, e)?;
            let cb = Cb {
                w: w.unwrap_or(0.0),
                h,
            };
            // Kept, as in `height_alone`.
            self.probing += 1;
            let high = self.layout_root(id, wide, None, cb, false).h;
            self.probing -= 1;
            self.forget(id);
            return (high > least + 0.01).then(|| (1, inner(high, e.y())));
        }
        if (grid || !row) && given(&l.height) && open(&l.width, &l.min_width) {
            let high = self.heights(id, h, e).0?;
            let least = Self::width_by_ratio(st, high, q, e);
            let wide = self.content_sizes(id).0;
            let wide = self.clamp_width(id, wide, w, 0.0, e);
            return (wide > least + 0.01).then(|| (0, inner(wide, e.x())));
        }
        None
    }

    /// Which sizes of an item are made of `auto` where that is the size of
    /// its line or area: the width and the height.
    #[inline]
    fn filled_sides(&self, id: u32) -> [bool; 2] {
        if self.rare(id) & rare::CALCULATED == 0 {
            return [false; 2];
        }
        let l = &self.st(id).layout;
        let of = |s: &Dim| matches!(s, Dim::Length(LengthPercentage::Calc(_))) && is_auto(s);
        match [of(&l.width), of(&l.height)] {
            [false, false] => [false; 2],
            sides => self.fills_sides(id, sides),
        }
    }

    #[cold]
    fn fills_sides(&self, id: u32, of: [bool; 2]) -> [bool; 2] {
        let b = self.t.b(id);
        let p = b.parent;
        if p == NONE || b.kind == Kind::Replaced || b.has(ABS) {
            return [false; 2];
        }
        let grid = match self.t.b(p).kind {
            Kind::Grid => true,
            Kind::Flex => false,
            _ => return [false; 2],
        };
        let auto = |v: &LengthOrAuto| *v == LengthOrAuto::Auto;
        let m = self.st(id).margin();
        let free = [
            !auto(m.left) && !auto(m.right),
            !auto(m.top) && !auto(m.bottom),
        ];
        let row = self.lies(p);
        [0, 1].map(|k| {
            let across = grid || (k == 1) == row;
            across && of[k] && (grid && k == 1 || free[k] && self.fills_side(id, k))
        })
    }

    /// What the calculation makes of a size that an item has because it fills
    /// its line or area, which is `size` large there.
    #[cold]
    fn sized_in_line(&mut self, id: u32, side: usize, size: f32, w: f32, cb: Cb, e: &Edges) -> f32 {
        let st = self.st(id);
        let (s, basis) = match side {
            0 => (&st.layout.width, Some(cb.w)),
            _ => (&st.layout.height, cb.h),
        };
        let p = self.t.b(id).parent;
        let grid = self.t.b(p).kind == Kind::Grid;
        let r = &self.st(p).rare;
        // Whether the content of the items says how large the line is.
        let open = match (grid, side) {
            (true, 0) => r.grid_template_columns.is_empty(),
            (true, _) => r.grid_template_rows.is_empty(),
            (false, 0) => r.flex_wrap != FlexWrap::Nowrap,
            (false, _) => r.flex_wrap != FlexWrap::Nowrap || cb.h.is_none(),
        };
        let mut v = size;
        if open || grid {
            let own = match side {
                0 => self.content_sizes_in(id, e).1,
                _ => {
                    self.natural = true;
                    self.probing += 1;
                    let h = self.layout_root(id, w, None, cb, false).h;
                    self.probing -= 1;
                    self.forget(id);
                    h
                }
            };
            let made = self.sized(id, s, own, basis, e, side);
            if (made - size).abs() < 0.01 {
                // It is as large as this item with its calculation already.
                return size;
            }
            if !grid {
                v = v.max(own);
            }
        }
        let v = self.sized(id, s, v, basis, e, side);
        match side {
            0 => self.clamp_width(id, v, basis, cb.w, e),
            _ => {
                let (_, min, max) = self.heights(id, basis, e);
                v.min(max).max(min)
            }
        }
    }

    /// The width that `calc-size()` makes of the one that `aspect-ratio` and
    /// the height of an item lead to, in a container that is `h` high inside.
    #[cold]
    fn width_of_height(
        &mut self,
        id: u32,
        grid: bool,
        w: Option<f32>,
        h: Option<f32>,
        e: &Edges,
    ) -> Option<f32> {
        let st = self.st(id);
        st.rare.aspect_ratio.ratio?;
        let high = match self.heights(id, h, e).0 {
            Some(high) => high,
            None => {
                let p = &self.st(self.t.b(id).parent).rare;
                let g = st.margin();
                let auto = |v: &LengthOrAuto| *v == LengthOrAuto::Auto;
                let one =
                    !grid && self.lies(self.t.b(id).parent) && p.flex_wrap == FlexWrap::Nowrap;
                if !one || !is_auto(&st.layout.height) || auto(g.top) || auto(g.bottom) {
                    return None;
                }
                if !self.fills_side(id, 1) {
                    return None;
                }
                let m = self.margins(id, 0.0);
                let line = h? - m[0] - m[2];
                self.sized(id, &st.layout.height, line, h, e, 1).max(e.y())
            }
        };
        self.ratio_width(id, high, w, w.unwrap_or(0.0), e)
    }

    /// How high the content makes an item, whatever its own height is.
    fn natural_height(
        &mut self,
        id: u32,
        w: Option<f32>,
        h: Option<f32>,
        outside: [f32; 4],
        e: &Edges,
    ) -> f32 {
        let max = self.content_sizes(id).1;
        let room = w.map_or(max, |w| (w - outside[1] - outside[3]).max(0.0));
        self.height_alone(id, true, (w, h), room, e)
    }

    /// The height of an item in a column, with its own height or without.
    fn height_alone(
        &mut self,
        id: u32,
        natural: bool,
        (w, h): (Option<f32>, Option<f32>),
        room: f32,
        e: &Edges,
    ) -> f32 {
        let own = &self.st(id).layout.width;
        let wide = match is_auto(own) && self.fills_line(id, false) {
            true => self.sized(id, own, room, w, e, 0),
            false => self.outer_sizes(id).1.min(room),
        };
        // Nothing refers to the container while the content is measured.
        let open = natural || is_auto(&self.st(id).layout.height);
        let cb = Cb {
            w: w.unwrap_or(0.0),
            h: h.filter(|_| !open),
        };
        self.natural = natural;
        // What is found is kept, or boxes in boxes would take twice as long
        // each time.
        self.probing += 1;
        let high = self.layout_root(id, wide, None, cb, false).h;
        self.probing -= 1;
        self.forget(id);
        high
    }

    /// The width that an item does not shrink below by itself.
    fn least_width(&mut self, id: u32, w: Option<f32>, e: &Edges) -> f32 {
        let min = self.content_sizes(id).0;
        match self.length(&self.st(id).layout.width, w).is_some() {
            true => self
                .width_value(id, &self.st(id).layout.width, w, 0.0, e)
                .map_or(min, |own| own.min(min)),
            false => min,
        }
    }

    /// The border box size that a `calc-size()` as the flex basis is.
    #[cold]
    fn calculated_basis(
        &mut self,
        id: u32,
        s: &Dim,
        (w, h): (Option<f32>, Option<f32>),
        outside: [f32; 4],
        e: &Edges,
    ) -> f32 {
        let own = &self.st(id).layout.width;
        let max = self.content_sizes(id).1;
        let room = w.map_or(max, |w| (w - outside[1] - outside[3]).max(0.0));
        if self.lies(self.t.b(id).parent) {
            // `auto` is what `width` says.
            let of = match waits(s, w.is_some()) {
                Some(Waits::Auto) => {
                    let room = if is_auto(own) { max } else { room };
                    self.width_value(id, own, w, room, e).unwrap_or(max)
                }
                _ => return self.width_value(id, s, w, room, e).unwrap_or(max),
            };
            return self.sized(id, s, of, w, e, 0);
        }
        let of = match waits(s, h.is_some()) {
            None if *s == Dim::Auto => self.height_alone(id, false, (w, h), room, e),
            None => 0.0,
            Some(Waits::Stretch) => h.map_or(0.0, |h| h - outside[0] - outside[2]),
            Some(_) => {
                let natural = waits(s, h.is_some()) == Some(Waits::Content);
                self.height_alone(id, natural, (w, h), room, e)
            }
        };
        self.sized(id, s, of, h, e, 1)
    }

    /// Whether an item is as wide as its line or area if its width is `auto`.
    fn fills_line(&self, id: u32, grid: bool) -> bool {
        self.fills_side(id, usize::from(!grid))
    }

    fn fills_side(&self, id: u32, side: usize) -> bool {
        matches!(self.used_side(id, side), Align::Auto | Align::Normal | Align::Stretch)
    }

    // Legacy boxes ignore align-self and use -webkit-box-align on both axes.
    fn used_side(&self, id: u32, side: usize) -> Align {
        let p = self.t.b(id).parent;
        let grid = p != NONE && self.t.b(p).kind == Kind::Grid;
        let across = usize::from(!grid || side == 1);
        match (self.own_sides(id, grid)[across], p) {
            (Align::Auto, NONE) => Align::Auto,
            (Align::Auto, p) if across == 0 => self.st(p).rare.justify_items,
            (Align::Auto, p) => legacy_box::align(self.st(p)),
            (side, _) => side,
        }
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

    /// About how many tracks and names a grid has at most, whatever its size.
    fn tracks_of(&self, id: u32, items: &[u32]) -> usize {
        let r = &self.st(id).rare;
        let areas = r.grid_template_areas.as_ref().map_or(0, |a| {
            (a.rows as usize + a.columns as usize).min(2 * MAX_TRACKS)
                + a.areas.len().min(MAX_AREAS)
        });
        // Tracks that there are only because items are in them, which can be
        // on both sides.
        let (mut line, mut spans) = (0u32, 0usize);
        for &c in items {
            let r = &self.st(c).rare;
            for l in [
                &r.grid_row_start,
                &r.grid_row_end,
                &r.grid_column_start,
                &r.grid_column_end,
            ] {
                match l {
                    GridLine::Auto => {}
                    GridLine::Line(n) | GridLine::Named(_, n) => line = line.max(n.unsigned_abs()),
                    GridLine::Span(n) | GridLine::SpanNamed(_, n) => {
                        spans += (*n).min(MAX_LINE as u32) as usize
                    }
                }
            }
        }
        let tracks = most_tracks(&r.grid_template_rows) + most_tracks(&r.grid_template_columns);
        // Stand-ins in lanes, which are larger than tracks.
        let lanes = crate::subgrid::is_lanes(self.st(id));
        let subs = items
            .iter()
            .filter(|c| lanes && self.takes(**c) != [false; 2]);
        let ghosts = 3 * (subs.count() * tracks).min(crate::subgrid::MAX_STAND_INS);
        tracks
            + ghosts
            + areas
            + 4 * line.min(MAX_LINE as u32) as usize
            + (spans + items.len()).min(MAX_ROWS as usize)
    }

    /// Adds up the tracks and names of a grid and those around it. This is the
    /// same however layout got there.
    fn nested(&mut self, id: u32) -> usize {
        let (mut way, mut at, mut sum) = (Vec::new(), id, 0);
        while at != NONE {
            let b = self.t.b(at);
            if b.kind == Kind::Grid {
                if let Some(known) = self.nested.get(&at) {
                    sum = *known;
                    break;
                }
                way.push(at);
            }
            at = b.parent;
        }
        for c in way.into_iter().rev() {
            sum += self.tracks_of(c, &self.flex_items(c));
            self.nested.insert(c, sum);
        }
        sum
    }

    /// Whether a container may be laid out twice. It has to count itself in
    /// `twice` as long as that takes.
    #[cold]
    fn may_repeat(&mut self) -> bool {
        self.reach = self.reach.max(self.twice + 1);
        self.twice < MAX_TWICE
    }

    /// Whether what was laid out alone in the box `id` could be different with
    /// all that is around it.
    pub fn is_too_deep(&self, id: u32) -> bool {
        if self.reach == 0 {
            return false;
        }
        // Those that are laid out twice or would be without a height.
        let (mut around, mut at) = (0, id);
        while at != NONE {
            let b = self.t.b(at);
            let twice = match b.kind {
                Kind::Grid => parts_of_height(self.st(at)) || thin_rows(self.st(at)),
                Kind::Flex => self.flex_items(at).iter().any(|c| self.collapsed(*c)),
                _ => false,
            };
            around += u32::from(twice);
            at = b.parent;
        }
        around + u32::from(self.reach) > u32::from(MAX_TWICE)
    }

    /// Whether a grid cannot be laid out as one: `taffy` cannot number its
    /// tracks, or they are too many together with those around.
    fn no_grid(&mut self, id: u32, items: &[u32]) -> bool {
        self.huge(items) || self.tracks_of(id, items) >= FEW_TRACKS && self.nested(id) > MAX_NESTED
    }

    /// Lays out the content of a flex or grid container of width `w`.
    pub fn layout_flex(
        &mut self,
        id: u32,
        w: f32,
        mut h: Option<f32>,
        limits: (f32, f32),
        basis: f32,
        full: bool,
    ) -> Laid {
        let around = self.twice;
        let sized = h.is_some() || self.loose || self.t.b(id).kind != Kind::Grid;
        if !sized && parts_of_height(self.st(id)) {
            // Such rows are as high as their content first, and then refer to
            // the height that comes from that.
            self.open = true;
            if !self.may_repeat() {
                // The rows stay as high as their content.
                return self.layout_flex_once(id, w, None, limits, basis, full);
            }
            self.twice += 1;
            h = Some(self.layout_flex_once(id, w, None, limits, basis, false).h);
        }
        if h.is_none()
            && self.t.b(id).kind == Kind::Grid
            && thin_rows(self.st(id))
            && self.may_repeat()
        {
            // Fractions that are less than one together refer to the height
            // that comes from them.
            self.twice += 1;
            h = Some(self.layout_flex_once(id, w, None, limits, basis, false).h);
        }
        let laid = self.layout_flex_once(id, w, h, limits, basis, full);
        self.twice = around;
        laid
    }

    fn zero_cross_margins(&self, c: u32, row: bool) -> bool {
        let m = self.st(c).margin();
        let margins = if row { [m.top, m.bottom] } else { [m.left, m.right] };
        margins.iter().all(|m| matches!(m, LengthOrAuto::Length(LengthPercentage::Px(0.0))))
    }

    fn stretch_candidate(&self, c: u32, row: bool, item: &Style) -> bool {
        // Content can have resolved CSS auto to a definite size before
        // Taffy sees the item (e.g. content taller than its aspect ratio).
        let cross = if row { item.size.height } else { item.size.width };
        if !cross.is_auto()
            || item.align_self.is_some_and(|a| a != AlignItems::STRETCH && a != AlignItems::NORMAL)
        {
            return false;
        }
        let st = self.st(c);
        let own = self.used_side(c, 1);
        let size = if row { &st.layout.height } else { &st.layout.width };
        matches!(own, Align::Normal | Align::Stretch)
            && matches!(size, Dim::Auto)
            && self.zero_cross_margins(c, row)
    }

    // Before distribution (Flexbox §9.4, §8.4), line sizes and mandatory
    // gaps must leave positive space. Sum in f64 so a small overflow isn't
    // lost at the container edge. Without a gap, zero-size lines can share
    // the next line's start. They add nothing to either used space or extent.
    fn lines_with_room(
        &self,
        list: &[u32],
        row: bool,
        available: f32,
        gap: f32,
    ) -> Option<LastLine> {
        let mut used = 0.0;
        let mut first = 0;
        let mut start = 0.0;
        let mut minimum = 0.0;
        let mut extent = 0.0_f32;
        for (i, &c) in list.iter().enumerate() {
            let b = self.t.b(c);
            let (pos, size) = if row { (b.y, b.h) } else { (b.x, b.w) };
            let own = self.used_side(c, 1);
            if !matches!(own, Align::Start | Align::FlexStart | Align::Normal | Align::Stretch)
                || !self.zero_cross_margins(c, row)
            {
                return None;
            }
            if i == 0 {
                start = pos;
            } else if pos != start {
                if pos < start {
                    return None;
                }
                used += f64::from(extent) + f64::from(gap);
                minimum = f64::from(start) + f64::from(extent) + f64::from(gap);
                first = i;
                start = pos;
                extent = 0.0;
            }
            extent = extent.max(size);
        }
        let free = f64::from(available) - (used + f64::from(extent));
        // A single group can hide more lines only if the first item
        // has zero cross size and no gap separates the lines.
        if first == 0 {
            let b = self.t.b(*list.first()?);
            if gap != 0.0 || (if row { b.h } else { b.w }) != 0.0 {
                return None;
            }
        }
        (free > 0.0).then_some(LastLine {
            first, start, extent, minimum, free,
        })
    }

    fn align_last_line(
        &mut self,
        list: &[u32],
        row: bool,
        end: f32,
        tolerance: f32,
        available: f32,
        gap: f32,
    ) {
        let Some(LastLine { first, start, extent, minimum, .. }) =
            self.lines_with_room(list, row, available, gap)
        else {
            return;
        };
        if first == 0 || f64::from(start) <= minimum || f64::from(end - extent) < minimum
            || start <= tolerance || start >= end || extent <= tolerance
            || (end - start - extent).abs() > tolerance
        {
            return;
        }
        for &c in &list[first..] {
            let b = self.t.m(c);
            if row {
                b.y = end - extent;
            } else {
                b.x = end - extent;
            }
        }
    }

    fn layout_flex_once(
        &mut self,
        id: u32,
        w: f32,
        h: Option<f32>,
        mut limits: (f32, f32),
        basis: f32,
        full: bool,
    ) -> Laid {
        let whole = std::mem::take(&mut self.whole);
        let around = self.twice;
        let e = self.edges(id, basis);
        let cw = (w - e.x()).max(0.0);
        let ch = h.map(|h| (h - e.y()).max(0.0));
        for c in self.t.children(id).collect::<Vec<_>>() {
            if self.t.b(c).has(ABS) {
                let b = self.t.m(c);
                (b.x, b.y) = (e.left(), e.top());
            }
        }
        let mut list = self.flex_items(id);
        let grid = self.t.b(id).kind == Kind::Grid;
        // Struts (CSS Flexbox 1 section 4.4): collapsed items with the size
        // they have before they collapse.
        let mut struts: Vec<(u32, f32, f32)> = Vec::new();
        // Too far inside they are like others.
        if !grid && !whole && list.iter().any(|c| self.collapsed(*c)) && self.may_repeat() {
            self.twice += 1;
            self.whole = true;
            let laid = self.layout_flex_once(id, w, h, limits, basis, false);
            let gone = list.iter().filter(|c| self.collapsed(**c));
            struts = gone.map(|c| (*c, self.t.b(*c).w, self.t.b(*c).h)).collect();
            if self.st(id).rare.flex_wrap == FlexWrap::Nowrap {
                list.retain(|c| !self.collapsed(*c));
                if self.lies(id) && h.is_none() {
                    limits.0 = limits.0.max(laid.h);
                }
                for &(c, w, h) in &struts {
                    let b = self.t.m(c);
                    (b.x, b.y) = (e.left(), e.top());
                    self.layout_root(c, w, Some(h), Cb { w: cw, h: ch }, full);
                }
            }
        }
        if grid && self.no_grid(id, &list) {
            // They are for this one.
            (self.open, self.loose) = (false, false);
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
        let vague = h.is_some() && limits.0 < 0.0;
        let mut style = self.container_style(id, Some(cw), ch, &e);
        if std::mem::take(&mut self.open) {
            let least = limits.0 - e.y();
            open_tracks(
                &mut style.grid_template_rows,
                &mut style.grid_auto_rows,
                least,
                limits.1.is_finite(),
            );
        }
        if h.is_none() {
            style.min_size.height = Lpa::length(limits.0);
            if limits.1.is_finite() {
                style.max_size.height = Lpa::length(limits.1);
            }
        }
        let mut items = Items::default();
        // In the order of the items.
        let mut struts = struts.into_iter().peekable();
        let loose = std::mem::take(&mut self.loose);
        let mut odd = false;
        let cross = if grid { None } else { self.flex_cross_axis(id) };
        for &c in &list {
            odd |= !loose
                && match cross {
                    None => grid && self.odd_baseline(c),
                    Some(axis) => self.odd_flex_baseline(c, axis),
                };
            let mut s = self.item_style(c, grid, Some(cw), ch.filter(|_| !vague));
            if loose {
                s.align_self = Some(AlignItems::START);
            }
            if let Some(strut) = struts.next_if(|s| s.0 == c) {
                let zero = taffy::LengthPercentageAuto::length(0.0);
                s = Style {
                    flex_basis: Dimension::length(0.0),
                    size: match self.lies(id) {
                        true => taffy::Size {
                            width: Dimension::length(0.0),
                            height: Dimension::length(strut.2),
                        },
                        false => taffy::Size {
                            width: Dimension::length(strut.1),
                            height: Dimension::length(0.0),
                        },
                    },
                    min_size: taffy::Size {
                        width: zero,
                        height: zero,
                    },
                    ..Style::DEFAULT
                };
            }
            if grid && self.takes(c) != [false; 2] {
                self.subgrid_span(c, &mut s);
            }
            items.push(c, s);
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
                height: !vague,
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
        let mut lead = None;
        if grid {
            if odd {
                lead = self.align_odd(id, &style, &mut items, input, false);
            }
            let _ = self.prepare_subgrids(id, &mut style, &mut items, input, false);
            settle_rows(&style, &mut items);
        } else if let Some(axis) = cross.filter(|_| odd) {
            lead = self.align_odd_flex(id, axis, &style, &mut items, input);
        }
        let row = self.lies(id);
        let r = &self.st(id).rare;
        let align = r.align_content;
        let available = if row { ch.unwrap_or(0.0) } else { cw };
        let gap = if row { &r.row_gap } else { &r.column_gap };
        let gap = finite(gap.resolve(available)).max(0.0);
        let wrapped = full && !grid && r.flex_wrap == FlexWrap::Wrap && list.len() > 1;
        // A large padding or border can make the position step coarser
        // than the local size step. Subtracting rounded positions would
        // then lose real stretch, so keep Taffy's sizes without a second pass.
        let cross_end = available + if row { e.top() } else { e.left() };
        let natural_line = if wrapped && available > 0.0
            && matches!(align, Align::Stretch | Align::Normal)
            && cross_end.next_up() - cross_end <= available.next_up() - available
            && items.iter().any(|(c, s)| self.stretch_candidate(c, row, s))
            && self.may_repeat()
        {
            // Measure the lines without the space distributed by stretch.
            let mut natural = style.clone();
            natural.align_content = AlignContent::FLEX_START;
            self.twice += 1;
            self.measure_flex(id, natural, items.clone(), input);
            self.twice -= 1;
            self.lines_with_room(&list, row, available, gap)
        } else {
            None
        };
        let dry = std::mem::replace(&mut self.dry, !full);
        let r = &self.st(id).rare;
        // `taffy` takes the first item even if that is at the other end.
        let back = !grid
            && (matches!(
                legacy_box::direction(self.st(id)),
                FlexDirection::RowReverse | FlexDirection::ColumnReverse
            ) || matches!(
                r.flex_wrap,
                FlexWrap::WrapReverse | FlexWrap::BalanceReverse
            ));
        let watched = (
            std::mem::replace(&mut self.watched, if back { id } else { NONE }),
            std::mem::take(&mut self.seen),
        );
        // natural_line requires may_repeat(). Dry layouts never defer again.
        let mut deferred = natural_line.as_ref().map(|line| Deferred {
            first: line.first,
            row,
            items: Vec::new(),
        });
        let out = self.compute(id, style, &items, grid, input, None, deferred.as_mut()).0;
        self.watched = watched.0;
        let seen = std::mem::replace(&mut self.seen, watched.1);
        self.dry = dry;
        let mut first = out.baselines.first.map(finite);
        if back && !odd {
            if let Some((c, _)) = self.lead_of_flex(id, false) {
                let b = self.t.b(c);
                let line = seen.iter().rev().find(|s| s.0 == c).and_then(|s| s.1);
                let line = line.map(|v| {
                    if scrolls(self.st(c)) {
                        v.clamp(0.0, b.h.max(0.0))
                    } else {
                        v
                    }
                });
                first = Some(b.y + line.unwrap_or(b.h));
            }
        }
        if let Some((c, distance)) = lead {
            first = Some(self.t.b(c).y + distance);
        }
        let [mx, my] = mirrored(self.st(id));
        if full {
            let cb = Cb { w: cw, h: ch };
            let high = finite(out.size.height);
            // Taffy accumulates fractional line sizes and gaps in f32.
            // Recover a shared cross-end edge before mirroring and relative
            // offsets. Keep fixed sizes intact and never round to pixels.
            if wrapped && (align == Align::SpaceBetween || natural_line.is_some()) {
                let end = if row { high - e.bottom() } else { w - e.right() };
                let tolerance = (2.0 * f32::EPSILON * end).min(1.0 / 1024.0);
                if align == Align::SpaceBetween {
                    self.align_last_line(&list, row, end, tolerance, available, gap);
                } else if let Some(line) = natural_line {
                    // Stretch separates coincident natural starts. Use the
                    // final shared start to select every item on the last line.
                    let cross_start = |c| {
                        let b = self.t.b(c);
                        if row { b.y } else { b.x }
                    };
                    let group = &list[line.first..];
                    let start = cross_start(group[group.len() - 1]);
                    let split = group.iter().rposition(|&c| cross_start(c) != start);
                    let last = line.first + split.map_or(0, |i| i + 1);
                    // Keep the shared edge and any gap. Only the final flexible
                    // size rounds, even if a different size sums to end in f32.
                    let target = end - start;
                    if start > line.start && start < end && target >= line.extent
                        && f64::from(target) <= f64::from(line.extent) + line.free
                        && (gap == 0.0 || split.is_none())
                    {
                        // Allow for accumulated f32 additions, bounded even
                        // for very long lists. Stretch must have actually
                        // increased the natural cross extent.
                        let drift = ((last + 2) as f32 * f32::EPSILON * end).min(1.0 / 512.0);
                        for (c, item) in items.iter().skip(last) {
                            let b = self.t.b(c);
                            let size = if row { b.h } else { b.w };
                            if size == target || size <= line.extent
                                || (size - target).abs() > drift
                                || !self.stretch_candidate(c, row, item)
                            {
                                continue;
                            }
                            // Stretch respects the item's cross-size limits (Flexbox §9.4).
                            // If the edge is out of bounds, keep Taffy's used border box.
                            let edges = self.edges(c, cw);
                            if row {
                                let (_, min, max) = self.heights(c, ch, &edges);
                                if target >= min && target <= max {
                                    self.t.m(c).h = target;
                                }
                            } else if self.clamp_width(c, target, Some(cw), cw, &edges) == target {
                                self.t.m(c).w = target;
                            }
                        }
                    }
                }
            }
            if let Some(line) = deferred {
                // Keep Taffy's main size, percentage bases and definiteness.
                self.probing += 1;
                for (c, mut request) in line.items {
                    let b = self.t.b(c);
                    let (width, height) = (b.w, b.h);
                    if row {
                        request.known_dimensions.height = Some(height);
                    } else {
                        request.known_dimensions.width = Some(width);
                    }
                    self.layout_item(c, &request);
                    self.set_size(c, width, height);
                }
                self.probing -= 1;
            }
            for &c in list.iter().filter(|_| mx || my) {
                let b = self.t.m(c);
                b.x = if mx { w - b.x - b.w } else { b.x };
                b.y = if my { high - b.y - b.h } else { b.y };
            }
            for c in list {
                self.offset_relative(c, cb);
            }
        }
        self.twice = around;
        Laid {
            h: finite(out.size.height),
            first,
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
        self.compute(id, style, &items, grid, input, None, None).0
    }

    /// Computes a grid only to find out where its items and tracks are.
    pub fn capture(&mut self, id: u32, style: Style, items: Items, input: LayoutInput) -> Found {
        let dry = std::mem::replace(&mut self.dry, true);
        let found = Some(Found::default());
        let out = self.compute(id, style, &items, true, input, found, None).1;
        self.dry = dry;
        out.unwrap_or_default()
    }

    /// Runs `taffy` on a flex container for the sizes of its items.
    pub fn measure_flex(&mut self, id: u32, style: Style, items: Items, input: LayoutInput) {
        let dry = std::mem::replace(&mut self.dry, true);
        self.compute(id, style, &items, false, input, None, None);
        self.dry = dry;
    }

    fn compute(
        &mut self,
        id: u32,
        style: Style,
        items: &Items,
        grid: bool,
        input: LayoutInput,
        found: Option<Found>,
        deferred: Option<&mut Deferred>,
    ) -> (LayoutOutput, Option<Found>) {
        self.probing += 1;
        let mut c = Container {
            engine: self,
            id,
            style,
            items,
            found,
            deferred,
        };
        let out = if grid && c.style.display == taffy::Display::GridLanes {
            taffy::compute_grid_lanes_layout(&mut c, node(0), input)
        } else if grid {
            taffy::compute_grid_layout(&mut c, node(0), input)
        } else {
            taffy::compute_flexbox_layout(&mut c, node(0), input)
        };
        let found = c.found;
        self.probing -= 1;
        (out, found)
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
        let mut known = input.known_dimensions;
        let filled = self.filled_sides(id);
        if let (true, Some(w)) = (filled[0], known.width) {
            known.width = Some(self.sized_in_line(id, 0, finite(w), 0.0, cb, &e));
        }
        let w = match known.width {
            Some(w) => w,
            None => {
                let m = self.margins(id, cb.w);
                let avail = match input.available_space.width {
                    // Without the margins.
                    AvailableSpace::Definite(v) => finite(v).max(0.0),
                    AvailableSpace::MinContent => 0.0,
                    AvailableSpace::MaxContent => 1e7,
                };
                let l = &self.st(id).layout;
                // What `auto` stands for is found below.
                let made = self.rare(id) & rare::CALCULATED != 0
                    && l.width.calc_size().is_some()
                    && is_auto(&l.width)
                    && self.t.b(id).kind != Kind::Replaced;
                let w = match own && !made {
                    true => self.width_value(id, &l.width, basis, avail, &e),
                    false => None,
                };
                if self.t.b(id).kind == Kind::Replaced {
                    let across = input.axis == RequestedAxis::Horizontal;
                    self.ignore = u8::from(!own && across);
                    // Without a natural size it is as wide as its container.
                    let avail = match input.available_space.width {
                        AvailableSpace::Definite(_) => avail,
                        _ => basis.map_or(avail, |b| (b - m[1] - m[3]).max(0.0)),
                    };
                    let (rw, rh) = self.replaced_size(id, basis, cb.h, avail);
                    let ratio = self.st(id).rare.aspect_ratio.ratio.is_some()
                        || (self.t.replaced.get(self.t.b(id).aux as usize))
                            .is_some_and(|r| r.ratio.is_some());
                    match known.height.filter(|_| ratio) {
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
                        let (min, max) = self.content_sizes_in(id, &e);
                        max.min(avail.max(min))
                    });
                    let w = match made && (own || filled[0]) {
                        true => self.sized(id, &self.st(id).layout.width, w, basis, &e, 0),
                        false => w,
                    };
                    match own || filled[0] {
                        true => self.clamp_width(id, w, basis, avail, &e),
                        false => w,
                    }
                }
            }
        };
        let mut w = finite(w).max(0.0);
        if self.t.b(id).kind == Kind::Table {
            w = w.max(self.content_sizes_in(id, &e).0);
        }
        let place = input.run_mode == RunMode::PerformLayout;
        let full = place && !self.dry;
        if !place && input.axis == RequestedAxis::Horizontal {
            return output(w, 0.0, None, None);
        }
        if let (true, Some(h)) = (filled[1], known.height) {
            known.height = Some(self.sized_in_line(id, 1, finite(h), w, cb, &e));
        }
        // Across the line it counts how high the calculation makes it.
        let made = filled[1]
            || self.rare(id) & rare::CALCULATED != 0
                && self.st(id).layout.height.calc_size().is_some()
                && self.lies(self.t.b(id).parent);
        self.natural = !own && !made && known.height.is_none();
        self.vague = known.height.is_some() && !input.known_dimensions_are_definite.height;
        let watched = self.watched;
        let laid = self.layout_root(id, w, known.height.map(finite), cb, full);
        if place && watched != NONE && self.t.b(id).parent == watched {
            self.seen.push((id, laid.first));
        }
        output(w, laid.h, laid.first, laid.last)
    }

    /// Intrinsic widths of a flex or grid container.
    pub fn flex_content_sizes(&mut self, id: u32) -> (f32, f32) {
        let e = self.edges(id, 0.0);
        if crate::build::turned_content(self.t.b(id), self.styles) {
            return self.turned_content_sizes(id, &e);
        }
        let mut list = self.flex_items(id);
        if self.t.b(id).kind == Kind::Flex {
            list.retain(|c| !self.collapsed(*c));
        }
        if self.t.b(id).kind == Kind::Grid {
            if self.no_grid(id, &list) {
                let mut out = (0.0f32, 0.0f32);
                for c in list {
                    let (a, z) = self.contribution(c);
                    out = (out.0.max(a), out.1.max(z));
                }
                return (out.0 + e.x(), out.1 + e.x());
            }
            self.tried += 1;
            let mut style = self.container_style(id, None, None, &e);
            let (high, least) = self.count_repeats(id, &mut style, &e);
            let limited = !style.max_size.width.is_auto();
            open_tracks(
                &mut style.grid_template_columns,
                &mut style.grid_auto_columns,
                least - e.x(),
                limited,
            );
            let mut items = Items::default();
            let mut odd = false;
            for &c in &list {
                odd |= self.odd_baseline(c);
                let mut s = self.item_style(c, true, None, None);
                if self.takes(c) != [false; 2] {
                    self.subgrid_span(c, &mut s);
                }
                items.push(c, s);
            }
            let mut style = style;
            let known_dimensions = taffy::Size {
                width: None,
                height: high,
            };
            let input = LayoutInput {
                known_dimensions,
                axis: RequestedAxis::Both,
                available_space: taffy::Size {
                    width: AvailableSpace::MaxContent,
                    height: AvailableSpace::MaxContent,
                },
                ..LayoutInput::HIDDEN
            };
            if odd {
                self.align_odd(id, &style, &mut items, input, true);
            }
            if self.prepare_subgrids(id, &mut style, &mut items, input, true) {
                // Its boxes have moved.
                self.forget(id);
            }
            let mut size = |space: AvailableSpace| {
                let input = LayoutInput {
                    run_mode: RunMode::ComputeSize,
                    sizing_mode: SizingMode::ContentSize,
                    axis: RequestedAxis::Horizontal,
                    known_dimensions,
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
        let row = self.lies(id);
        let gap = r.column_gap.to_px().map_or(0.0, finite);
        let gaps = gap * list.len().saturating_sub(1) as f32;
        let one_line = row && r.flex_wrap == FlexWrap::Nowrap;
        let legacy = legacy_box::legacy(self.st(id));
        let align = legacy_box::align(self.st(id));
        // The height of the line, if it does not depend on the content.
        let line = match one_line {
            true => self.known_heights(id, &e).0,
            false => None,
        };
        let line = line.map(|h| (h - e.y()).max(0.0));
        let (mut widest, mut sum) = ((0.0f32, 0.0f32), (0.0f32, 0.0f32));
        for &c in &list {
            let (mut a, mut z) = self.contribution(c);
            if let Some(w) = line.and_then(|h| self.stretched_width(c, h, align)) {
                (a, z) = (w, w);
            }
            if row {
                (a, z) = self.by_basis(c, (a, z));
            }
            // Flexbox §9.9.3 keeps a scroller's intrinsic contribution even
            // when its automatic minimum is zero. Only legacy boxes use
            // -webkit-box-flex to shrink that contribution.
            if row && legacy {
                let k = self.st(c);
                if k.extra().box_flex > 0.0
                    && is_auto(&k.layout.width)
                    && k.layout.min_width == Dim::Auto
                    && scrolls(k)
                {
                    a = a.min(self.edges(c, 0.0).x());
                }
            }
            widest = (widest.0.max(a), widest.1.max(z));
            sum = (sum.0 + a, sum.1 + z);
        }
        let (high, most) = match row || r.flex_wrap == FlexWrap::Nowrap {
            true => (None, f32::INFINITY),
            false => {
                let (high, _, most) = self.known_heights(id, &e);
                (high, most)
            }
        };
        let lines = r.flex_wrap == FlexWrap::Balance && r.flex_line_count > 1;
        if high.is_some() || most.is_finite() || lines {
            let max = self.columns_width(id, &list, high, most, &e);
            return (widest.0 + e.x(), max.max(widest.0 + e.x()));
        }
        let (min, max) = match (row, r.flex_wrap) {
            (false, _) => widest,
            (true, FlexWrap::Nowrap) => (sum.0 + gaps, sum.1 + gaps),
            (true, _) => (widest.0, sum.1 + gaps),
        };
        (min + e.x(), max + e.x())
    }

    /// Limits of the size decide how often tracks of a grid are repeated.
    /// Gives the height if that matters and is known, and the least width.
    fn count_repeats(&mut self, id: u32, style: &mut Style, e: &Edges) -> (Option<f32>, f32) {
        let st = self.st(id);
        let mut least = 0.0;
        if repeats(&st.rare.grid_template_columns) {
            let basis = self.repeat_basis;
            let l = &st.layout;
            let mut min = self.width_value(id, &plain(&l.min_width), basis, 0.0, e);
            let max = self.width_value(id, &plain(&l.max_width), basis, 0.0, e);
            if let (None, Some(q)) = (min, st.rare.aspect_ratio.ratio) {
                let (_, h, _) = self.known_heights(id, e);
                if h > e.y() && q.is_finite() {
                    min = Some(finite((h - e.y()) * q) + e.x());
                }
            }
            if let Some(v) = min {
                least = v;
                style.min_size.width = Lpa::length(v);
            }
            if let Some(v) = max {
                style.max_size.width = Lpa::length(v);
            }
        }
        if !repeats(&st.rare.grid_template_rows) {
            return (None, least);
        }
        let (h, min, max) = self.known_heights(id, e);
        style.min_size.height = Lpa::length(min);
        if max.is_finite() {
            style.max_size.height = Lpa::length(max);
        }
        (h, least)
    }

    /// The width of a container whose items fill columns of a known height.
    fn columns_width(
        &mut self,
        id: u32,
        list: &[u32],
        high: Option<f32>,
        most: f32,
        e: &Edges,
    ) -> f32 {
        self.tried += 1;
        let inner = high.map(|h| (h - e.y()).max(0.0));
        let mut style = self.container_style(id, None, inner, e);
        if most.is_finite() {
            style.max_size.height = Lpa::length(most);
        }
        let mut items = Items::default();
        let part = |s: &Dim| matches!(s, Dim::Length(l) if l.has_percent());
        for &c in list {
            let mut s = self.item_style(c, false, None, inner);
            if s.aspect_ratio.is_some() && s.size.height.is_auto() && part(&self.st(c).layout.width)
            {
                // Its basis is as high as the width that it has for now says.
                let e = self.edges(c, 0.0).x();
                let w = self.content_sizes(c).1;
                let content = s.box_sizing == taffy::BoxSizing::ContentBox;
                s.size.width = Dimension::length(if content { w - e } else { w });
            }
            items.push(c, s);
        }
        let input = LayoutInput {
            run_mode: RunMode::ComputeSize,
            sizing_mode: SizingMode::ContentSize,
            axis: RequestedAxis::Both,
            known_dimensions: taffy::Size {
                width: None,
                height: high,
            },
            known_dimensions_are_definite: taffy::Size {
                width: false,
                height: high.is_some(),
            },
            available_space: taffy::Size {
                width: AvailableSpace::MaxContent,
                height: match most.is_finite() {
                    true => AvailableSpace::Definite(most),
                    false => AvailableSpace::MaxContent,
                },
            },
            ..LayoutInput::HIDDEN
        };
        self.run_taffy(id, style, items, false, input).size.width
    }

    /// Whether the items of a flex container are next to each other.
    pub fn lies(&self, id: u32) -> bool {
        id != NONE
            && matches!(
                legacy_box::direction(self.st(id)),
                FlexDirection::Row | FlexDirection::RowReverse
            )
    }

    /// What an item adds to the width of its container: items that cannot
    /// shrink are at least as wide as their flex basis, and those that cannot
    /// grow at most.
    fn by_basis(&mut self, id: u32, (min, max): (f32, f32)) -> (f32, f32) {
        let st = self.st(id);
        let r = &st.rare;
        let parent = self.t.b(id).parent;
        if parent != NONE && legacy_box::legacy(self.st(parent)) {
            // The old model always starts at the item's own size.
            return (min, max);
        }
        let (grows, shrinks) = (r.flex_grow > 0.0, r.flex_shrink > 0.0);
        let basis = match &r.flex_basis {
            FlexBasis::Length(l) => l.to_px(),
            _ => None,
        };
        if grows && shrinks || basis.is_none() && shrinks {
            return (min, max);
        }
        let m = self.margins(id, 0.0);
        let m = m[1] + m[3];
        let bases = match basis {
            Some(v) => {
                let e = self.edges(id, 0.0);
                let v = Self::border_box(st, finite(v), e.x(), 0.0);
                let v = self.clamp_width(id, v, None, f32::MAX, &e) + m;
                (v, v)
            }
            None => (min, max),
        };
        let fit = |v: f32, base: f32| {
            let v = if grows { v } else { v.min(base) };
            if shrinks {
                v
            } else {
                v.max(base)
            }
        };
        let (min, max) = (fit(min, bases.0), fit(max, bases.1));
        if basis.is_none() {
            return (min, max);
        }
        let e = self.edges(id, 0.0);
        let mut least = 0.0;
        if st.layout.min_width == Dim::Auto && !scrolls(st) {
            // Nor do they get narrower than their content.
            least = self.content_sizes(id).0;
            if let Some(w) = self.width_value(id, &plain(&st.layout.width), None, 0.0, &e) {
                least = least.min(w);
            }
        }
        let mut within = |v: f32| self.clamp_width(id, (v - m).max(least), None, 0.0, &e) + m;
        (within(min), within(max))
    }

    /// The width with margins of an item with an `aspect-ratio` that is as high
    /// as its line.
    fn stretched_width(&mut self, id: u32, line: f32, align: Align) -> Option<f32> {
        let st = self.st(id);
        st.rare.aspect_ratio.ratio?;
        let own = match self.own_sides(id, false)[1] {
            Align::Auto => align,
            own => own,
        };
        let m = st.margin();
        let auto = |v: &LengthOrAuto| *v == LengthOrAuto::Auto;
        if !matches!(own, Align::Normal | Align::Stretch)
            || !is_auto(&st.layout.height)
            || auto(m.top)
            || auto(m.bottom)
        {
            return None;
        }
        let (m, e) = (self.margins(id, 0.0), self.edges(id, 0.0));
        let (_, min, max) = self.heights(id, Some(line), &e);
        let h = (line - m[0] - m[2]).min(max).max(min).max(e.y());
        Some(self.ratio_width(id, h, None, 0.0, &e)? + m[1] + m[3])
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

#[test]
fn flex_column_preserves_input_auto_min_height_when_message_wraps() {
    let p = crate::tests::page(
        "<style>
         form { display:flex; flex-direction:column; width:50px; height:84px }
         input { overflow:clip; font:16px/20px sans-serif; border:0; padding:0 }
         button { flex:none; height:20px; box-sizing:border-box }
         span { flex:none; font:10px/20px monospace }
         </style>
         <form><input id=before value=demo><button>Go</button></form>
         <form><input id=after value=demo><button>Go</button><span id=msg>aaaaaa bbbbbb cccccc</span></form>
         <form><input id=zero style='min-height:0' value=demo><button>Go</button><span>aaaaaa bbbbbb cccccc</span></form>",
    );
    assert_eq!(p.rect("msg").height, 60.0);
    assert_eq!(p.rect("zero").height, 4.0);
    assert!(p.rect("before").height > 4.0);
    assert_eq!(p.rect("after").height, p.rect("before").height);
}
