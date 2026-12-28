//! Subgrids (CSS Grid 2 section 9). A subgrid takes tracks from the grid
//! around it, and its items have a say in how large these are.
//!
//! `taffy` knows nothing of this. So a grid with subgrids is computed in
//! steps: where the items are; the columns, with stand-ins ([`Ghost`]) for the
//! items of subgrids; the rows likewise; and then everything, while each
//! subgrid gets the tracks it covers as a fixed template.

use std::collections::HashMap;
use std::rc::Rc;

use lean_style::{
    Align, ComputedStyle, Direction, Display, GridLine, GridRepeat, GridTrack, TrackBreadth,
    TrackSize,
};
use taffy::{GridPlacement, LayoutInput, Line};

use crate::boxes::*;
use crate::engine::{finite, Engine};
use crate::flex::{
    add_names, cut_names, template_of, Items, Name, Style, GHOSTS, MAX_AREAS, MAX_NAME, MAX_NAMES,
};

/// The most lines that all subgrids of a page keep together, 28 bytes each
/// without names. A subgrid gets what is left, and always a few.
const MAX_LINES: usize = if cfg!(test) { 100_000 } else { 4_000_000 };
const FEW_LINES: usize = 16;

/// The part of a grid's lines that a subgrid covers, in its own order.
#[derive(Clone, Debug, PartialEq)]
pub struct Lines {
    /// The tracks without the edges of the subgrid and with its own gaps.
    pub sizes: Vec<f32>,
    pub gap: f32,
    /// Names of the lines, from both grids.
    pub names: Vec<Vec<Rc<str>>>,
}

/// What a subgrid takes from the grid around it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Shared {
    pub columns: Option<Lines>,
    pub rows: Option<Lines>,
}

impl Shared {
    /// How many lines there are along an axis.
    fn lines(&self, axis: usize) -> usize {
        let lines = if axis == 0 { &self.columns } else { &self.rows };
        lines.as_ref().map_or(0, |l| l.sizes.len())
    }

    pub fn bytes(&self) -> usize {
        let of = |l: &Lines| {
            let names = |n: &Vec<Name>| size_of::<Vec<Name>>() + n.capacity() * size_of::<Name>();
            l.sizes.capacity() * 4 + l.names.iter().map(names).sum::<usize>()
        };
        let lines = self.columns.iter().chain(&self.rows);
        size_of::<Shared>() + 32 + lines.map(of).sum::<usize>()
    }
}

/// Takes the place of an item of a subgrid while the tracks are sized.
#[derive(Clone, Copy, Debug)]
pub struct Ghost {
    /// Width with margins, for as little and as much room as it wants.
    pub min: f32,
    pub max: f32,
    pub height: f32,
    /// It is a scroll container, which can be smaller than its content.
    pub shrinks: bool,
}

/// Lines around an item, counted from the first track, implicit or not.
#[derive(Clone, Copy, Debug, Default)]
pub struct Slot {
    pub rows: (usize, usize),
    pub columns: (usize, usize),
}

/// What [`Engine::most_lines`] has given away.
#[derive(Default)]
pub struct Given {
    /// By subgrid and axis.
    known: HashMap<(u32, usize), usize>,
    /// All of them. `None` until somebody asks.
    used: Option<usize>,
}

/// Areas along one axis: name, first and last line, counted from 1.
type Areas = Vec<(Name, u16, u16)>;

fn areas_of(style: &Style, axis: usize) -> Areas {
    let all = style.grid_template_areas.iter().flat_map(|a| &a.areas);
    all.map(|a| match axis {
        0 => (a.name.clone(), a.column_start, a.column_end),
        _ => (a.name.clone(), a.row_start, a.row_end),
    })
    .collect()
}

/// Moves lines that a subgrid does not have to its edges.
fn keep_inside(line: &mut Line<taffy::GridPlacement<Name>>, lines: &Lines, areas: &Areas) {
    use taffy::GridPlacement as At;
    let n = lines.sizes.len() as i32;
    let has = |i: i32, name: &str| {
        let area = |a: &(Name, u16, u16)| {
            let edge = |at: u16, end: &str| {
                at as i32 == i + 1 && name.strip_prefix(&*a.0).is_some_and(|r| r == end)
            };
            edge(a.1, "-start") || edge(a.2, "-end")
        };
        lines.names[i as usize].iter().any(|l| **l == *name) || areas.iter().any(area)
    };
    // The lines beyond the last one count as having any name.
    let named = |name: &str, k: i32| {
        let mut left = k.abs();
        let mut find = |i: i32| {
            left -= has(i, name) as i32;
            left == 0
        };
        match k {
            0.. => (0..=n).find(|i| find(*i)).unwrap_or(n + left),
            _ => (0..=n).rev().find(|i| find(*i)).unwrap_or(-left),
        }
    };
    // `k` lines with a name away from a line.
    let along = |name: &str, k: i32, from: i32, step: i32| {
        let (mut at, mut left) = (from, k.max(1));
        while left > 0 && (-k..=n + k).contains(&at) {
            at += step;
            left -= !(0..=n).contains(&at) as i32 | has(at.clamp(0, n), name) as i32;
        }
        at
    };
    let index = |l: &At<Name>, side: &str| match l {
        At::Line(v) => Some(match v.as_i16() as i32 {
            v if v > 0 => v - 1,
            v => n + 1 + v,
        }),
        At::NamedLine(name, 0) => {
            let area = format!("{name}-{side}");
            let edge = (0..=n).find(|i| has(*i, &area));
            Some(edge.unwrap_or_else(|| named(name, 1)))
        }
        At::NamedLine(name, k) => Some(named(name, *k as i32)),
        _ => None,
    };
    let other = |l: &At<Name>, from: i32, step: i32| match l {
        At::Span(k) => Some(from + *k as i32 * step),
        At::Auto => Some(from + step),
        At::NamedSpan(name, k) => {
            // Without any such line there is nothing to count beyond the edges.
            let from = match (0..=n).any(|i| has(i, name)) {
                true => from,
                false => from.clamp(0, n),
            };
            Some(along(name, *k as i32, from, step))
        }
        _ => None,
    };
    let (a, z) = match (index(&line.start, "start"), index(&line.end, "end")) {
        (Some(a), Some(z)) if a != z => (a.min(z), a.max(z)),
        (Some(a), Some(_)) => (a, a + 1),
        (Some(a), None) => match other(&line.end, a, 1) {
            Some(z) => (a.min(z - 1), z),
            None => return,
        },
        (None, Some(z)) => match other(&line.start, z, -1) {
            Some(a) => (a, z),
            None => return,
        },
        _ => return,
    };
    let z = z.clamp(1, n.max(1));
    let a = a.clamp(0, z - 1);
    let to = |v: i32| line_at(v + 1);
    *line = Line {
        start: to(a),
        end: to(z),
    };
}

/// Where the tracks of one axis are.
#[derive(Clone, Debug, Default)]
pub struct Axis {
    /// Tracks in front of the explicit ones.
    before: usize,
    explicit: usize,
    /// Start and end of each track.
    tracks: Vec<Line<f32>>,
    names: Vec<Vec<Name>>,
}

/// A line that is known to be there, counted from 1 or backwards from -1. Those
/// that a page asks for end at 1,000, but there can be more tracks.
fn line_at(n: i32) -> taffy::GridPlacement<Name> {
    let most = i16::MAX as i32;
    taffy::GridPlacement::Line((n.clamp(-most, most) as i16).into())
}

impl Axis {
    fn new(t: &taffy::DetailedGridTracksInfo<Name>) -> Axis {
        Axis {
            before: t.negative_implicit_tracks as usize,
            explicit: t.explicit_tracks as usize,
            tracks: t.positions.clone(),
            names: (0..=t.positions.len())
                .map(|i| t.names_for_line(i).to_vec())
                .collect(),
        }
    }

    fn gap(&self, i: usize) -> f32 {
        match (self.tracks.get(i), self.tracks.get(i + 1)) {
            (Some(a), Some(b)) => (b.start - a.end).max(a.start - b.end).max(0.0),
            _ => 0.0,
        }
    }

    /// A line that exists, for an item.
    fn line(&self, i: usize) -> taffy::GridPlacement<Name> {
        let at = i as i32 - self.before as i32;
        line_at(match at {
            0.. => at + 1,
            _ => at - self.explicit as i32 - 1,
        })
    }
}

/// What a run of `taffy` found out.
#[derive(Clone, Debug, Default)]
pub struct Found {
    pub rows: Axis,
    pub columns: Axis,
    pub slots: Vec<Slot>,
}

impl Found {
    fn axis(&self, axis: usize) -> &Axis {
        if axis == 0 {
            &self.columns
        } else {
            &self.rows
        }
    }

    pub fn grid(t: &taffy::DetailedGridInfo<Name>) -> Found {
        let at = |a: u16, z: u16| (a as usize - 1, z as usize - 1);
        Found {
            rows: Axis::new(&t.rows),
            columns: Axis::new(&t.columns),
            slots: t
                .items
                .iter()
                .map(|i| Slot {
                    rows: at(i.row_start, i.row_end),
                    columns: at(i.column_start, i.column_end),
                })
                .collect(),
        }
    }

    pub fn lanes(t: &taffy::DetailedGridLanesInfo<Name>) -> Found {
        let mut out = Found::default();
        let columns = t.columns().is_some();
        *if columns {
            &mut out.columns
        } else {
            &mut out.rows
        } = Axis::new(&t.tracks);
        out.slots = t
            .items
            .iter()
            .map(|i| {
                let at = (i.start as usize - 1, i.end as usize - 1);
                match columns {
                    true => Slot {
                        columns: at,
                        ..Slot::default()
                    },
                    false => Slot {
                        rows: at,
                        ..Slot::default()
                    },
                }
            })
            .collect();
        out
    }
}

fn is_subgrid(list: &[GridTrack]) -> bool {
    matches!(list.first(), Some(GridTrack::Subgrid))
}

/// The axes, columns first, in which a style asks for the tracks around it.
pub fn asks(st: &ComputedStyle) -> [bool; 2] {
    let r = &st.rare;
    let mut out = [
        is_subgrid(&r.grid_template_columns),
        is_subgrid(&r.grid_template_rows),
    ];
    if out != [false; 2] && is_lanes(st) {
        // The other axis of lanes has no tracks.
        out[!lanes_are_rows(st) as usize] = false;
    }
    out
}

pub fn is_lanes(st: &ComputedStyle) -> bool {
    matches!(
        st.layout.display,
        Display::GridLanes | Display::InlineGridLanes
    )
}

/// The axis of the tracks of `display: grid-lanes`.
pub fn lanes_are_rows(st: &ComputedStyle) -> bool {
    let r = &st.rare;
    let none = |l: &[GridTrack]| l.is_empty();
    r.grid_lanes_direction
        .rows
        .unwrap_or(none(&r.grid_template_columns) && !none(&r.grid_template_rows))
}

/// Along which axes lanes run from the end to the start: `track-reverse` and
/// `fill-reverse`. They are laid out as if they did not, and then mirrored, with
/// the box and its items.
pub fn mirrored(st: &ComputedStyle) -> [bool; 2] {
    let mut out = [false; 2];
    if is_lanes(st) {
        let (rows, d) = (lanes_are_rows(st), &st.rare.grid_lanes_direction);
        out[rows as usize] = d.track_reverse;
        out[!rows as usize] = d.fill_reverse;
    }
    out
}

/// The axis of tracks that are laid out from the last to the first. Only the
/// order in which items take them is another one: numbers and names of lines
/// are still those of `grid-template-*`.
pub fn reversed_tracks(st: &ComputedStyle) -> Option<usize> {
    let yes = is_lanes(st) && st.rare.grid_lanes_direction.track_reverse;
    yes.then(|| lanes_are_rows(st) as usize)
}

/// A list of tracks from the end to the start.
pub fn reverse_tracks(list: &[GridTrack]) -> Vec<GridTrack> {
    let turn = |t: &GridTrack| match t {
        GridTrack::Repeat(n, inner) => GridTrack::Repeat(*n, reverse_tracks(inner).into()),
        t => t.clone(),
    };
    list.iter().rev().map(turn).collect()
}

/// Lines counted from the other end.
pub fn reverse_lines(l: Line<GridPlacement<Name>>) -> Line<GridPlacement<Name>> {
    let turn = |p| match p {
        GridPlacement::Line(n) => GridPlacement::Line((-n.as_i16()).into()),
        GridPlacement::NamedLine(name, n) => GridPlacement::NamedLine(name, -n),
        p => p,
    };
    Line {
        start: turn(l.end),
        end: turn(l.start),
    }
}

/// Whether tracks take all the room there is if nothing else is asked for.
pub fn may_stretch(list: &[GridTrack]) -> bool {
    let auto = |b: &TrackBreadth| matches!(b, TrackBreadth::Auto | TrackBreadth::Fr(_));
    list.iter().all(|t| matches!(t, GridTrack::LineNames(_)))
        || list.iter().any(|t| match t {
            GridTrack::Size(TrackSize::Breadth(b) | TrackSize::MinMax(_, b)) => auto(b),
            GridTrack::Repeat(_, inner) => may_stretch(inner),
            _ => false,
        })
}

/// What an alignment is in the mirror. `flex-start` and `normal` go with the
/// direction of the lanes and stay.
pub fn mirror_align(a: Align, yes: bool) -> Align {
    let (to, safe) = a.safety();
    let (plain, with) = match to {
        _ if !yes => return a,
        Align::Start | Align::SelfStart | Align::Left => (Align::End, Align::SafeEnd),
        Align::End | Align::SelfEnd | Align::Right => (Align::Start, Align::SafeStart),
        _ => return a,
    };
    if safe {
        with
    } else {
        plain
    }
}

/// The names that a subgrid gives to its `n + 1` lines.
fn own_names<'a>(list: &'a [GridTrack], n: usize) -> Vec<Vec<Name>> {
    let mut out = vec![Vec::new(); n + 1];
    let names = |t: &'a GridTrack| match t {
        GridTrack::LineNames(n) => Some(&**n),
        _ => None,
    };
    let fixed: usize = list
        .iter()
        .map(|t| match t {
            GridTrack::LineNames(_) => 1,
            GridTrack::Repeat(GridRepeat::Count(n), l) => *n as usize * l.len(),
            _ => 0,
        })
        .sum();
    let mut lines = out.iter_mut();
    let mut left = MAX_NAMES;
    // Whether there may be more lines.
    let mut put = |n: &[Name]| match lines.next() {
        Some(l) => {
            add_names(l, n, &mut left);
            true
        }
        None => false,
    };
    for t in list {
        let more = match t {
            GridTrack::LineNames(n) => put(n),
            GridTrack::Repeat(count, l) => {
                let times = match count {
                    GridRepeat::Count(k) => *k as usize,
                    _ => {
                        let len = l.iter().filter_map(names).count();
                        (n + 1).saturating_sub(fixed) / len.max(1)
                    }
                };
                (0..times).all(|_| l.iter().filter_map(names).all(&mut put))
            }
            _ => true,
        };
        if !more {
            break;
        }
    }
    out
}

/// The names that a subgrid gives to its lines, as `getComputedStyle()`
/// has them.
pub fn template_text(shared: &Shared, st: &ComputedStyle, rows: bool) -> Option<String> {
    let r = &st.rare;
    let (lines, list) = match rows {
        true => (&shared.rows, &r.grid_template_rows),
        false => (&shared.columns, &r.grid_template_columns),
    };
    let mut out = String::from("subgrid");
    for names in own_names(list, lines.as_ref()?.sizes.len()) {
        out += &format!(" [{}]", names.join(" "));
    }
    Some(out)
}

/// The number of tracks that a subgrid without a placement spans.
fn own_span(list: &[GridTrack]) -> u32 {
    let lines: usize = list
        .iter()
        .map(|t| match t {
            GridTrack::LineNames(_) => 1,
            GridTrack::Repeat(GridRepeat::Count(n), l) => *n as usize * l.len(),
            // As often as needed, but at least once.
            GridTrack::Repeat(_, l) => l.len(),
            _ => 0,
        })
        .sum();
    (lines as u32).saturating_sub(1).max(1)
}

/// Stand-ins and the tracks they are in.
type Ghosts = Vec<(Ghost, (usize, usize))>;

/// The most stand-ins in lanes for subgrids that can be anywhere.
pub const MAX_STAND_INS: usize = 20_000;

/// Where those of [`largest`] are if they count in each of `n` tracks. If they
/// are too many, only the first ones ask for room.
fn everywhere(all: &Ghosts, n: usize) -> Ghosts {
    let most = (MAX_STAND_INS / n.max(1)).max(1);
    let mut out = Ghosts::new();
    for (g, at) in all.iter().take(most) {
        let span = at.1 - at.0;
        out.extend((0..n.saturating_sub(span) + 1).map(|p| (*g, (p, p + span))));
    }
    out
}

/// Keeps one stand-in in `out` for all that are in as many tracks.
fn largest(all: &Ghosts, out: &mut Ghosts) {
    for (g, at) in all {
        let same = |o: &&mut (Ghost, (usize, usize))| {
            o.1 .1 - o.1 .0 == at.1 - at.0 && o.0.shrinks == g.shrinks
        };
        match out.iter_mut().find(same) {
            Some((o, _)) => {
                o.min = o.min.max(g.min);
                o.max = o.max.max(g.max);
                o.height = o.height.max(g.height);
            }
            None => out.push((*g, *at)),
        }
    }
}

/// The heights of rows and the gap between them.
#[derive(Clone, Debug)]
struct Heights(Vec<f32>, f32);

impl Heights {
    fn part(&self, at: (usize, usize)) -> Option<Heights> {
        let sizes = self.0.get(at.0..at.1).filter(|s| !s.is_empty())?;
        Some(Heights(sizes.to_vec(), self.1))
    }

    fn sum(&self, at: (usize, usize)) -> f32 {
        let gaps = (at.1 - at.0).saturating_sub(1) as f32 * self.1;
        self.0
            .get(at.0..at.1)
            .map_or(0.0, |s| s.iter().sum::<f32>() + gaps)
    }
}

/// Extra room at both ends of an item of a subgrid.
#[derive(Clone, Copy, Default)]
struct Ends(f32, f32);

impl Engine<'_> {
    /// The tracks that a box takes from the grid around it.
    pub fn shared(&self, id: u32) -> Option<&Rc<Shared>> {
        match self.t.shared.is_empty() {
            true => None,
            // It may be from before the style changed.
            false => (self.t.shared.get(&id)).filter(|_| self.takes(id) != [false; 2]),
        }
    }

    /// Whether an item takes tracks from its grid: columns, rows.
    pub fn takes(&self, id: u32) -> [bool; 2] {
        if id >= GHOSTS || self.t.b(id).kind != Kind::Grid {
            return [false; 2];
        }
        let st = self.st(id);
        let c = st.contains();
        if c.has(lean_style::Contain::LAYOUT)
            || c.has(lean_style::Contain::PAINT)
            || st.rare.container_type != lean_style::ContainerType::Normal
        {
            return [false; 2];
        }
        let mut out = asks(st);
        let parent = self.t.b(id).parent;
        if out != [false; 2] {
            let around = self.st(parent);
            if self.t.b(parent).kind != Kind::Grid {
                return [false; 2];
            }
            if is_lanes(around) {
                out[!lanes_are_rows(around) as usize] = false;
            }
        }
        out
    }

    /// Whether an item does not say in which column or row it wants to be.
    fn is_free(&self, id: u32, axis: usize) -> bool {
        let r = &self.st(id).rare;
        let (a, z) = match axis {
            0 => (&r.grid_column_start, &r.grid_column_end),
            _ => (&r.grid_row_start, &r.grid_row_end),
        };
        let free = |l: &GridLine| {
            matches!(
                l,
                GridLine::Auto | GridLine::Span(_) | GridLine::SpanNamed(..)
            )
        };
        free(a) && free(z)
    }

    /// How many of the `n` tracks that a subgrid covers it gets for itself. If
    /// that is not all, the last one stands for the rest. The answer does not
    /// get less for the same subgrid.
    fn most_lines(&mut self, id: u32, axis: usize, n: usize) -> usize {
        if n <= FEW_LINES {
            return n;
        }
        let known = self.lines.known.get(&(id, axis)).copied();
        let mut most = known.unwrap_or(0);
        if n > most {
            let shared = &self.t.shared;
            let old = || {
                shared
                    .values()
                    .map(|s| s.lines(0) + s.lines(1))
                    .sum::<usize>()
            };
            let used = self.lines.used.get_or_insert_with(old);
            if known.is_none() {
                // What it has from before is replaced.
                *used -= shared.get(&id).map_or(0, |s| s.lines(axis)).min(*used);
            }
            let more = (n - most).min(MAX_LINES.saturating_sub(*used));
            *used += more;
            most = (most + more).max(FEW_LINES);
            self.lines.known.insert((id, axis), most);
        }
        n.min(most)
    }

    fn share(&mut self, id: u32, mut new: Shared) {
        // Each subgrid copies the names of the grid around it. If there are
        // many, each has only few: still 800 after 1,000 subgrids, and always
        // four for each line.
        let most = MAX_NAMES / (1 + self.t.shared.len() / 4);
        for l in [&mut new.columns, &mut new.rows].into_iter().flatten() {
            let most = most.max(4 * l.names.len());
            cut_names(&mut l.names, most);
        }
        let old = self.t.shared.get(&id).map(|s| &**s);
        let none = new == Shared::default();
        if old == Some(&new) || old.is_none() && none {
            return;
        }
        match none {
            true => drop(self.t.shared.remove(&id)),
            false => drop(self.t.shared.insert(id, Rc::new(new))),
        }
        self.memory.forget(id);
    }

    /// The span of a subgrid that has none of its own.
    pub fn subgrid_span(&self, id: u32, style: &mut Style) {
        let takes = self.takes(id);
        let r = &self.st(id).rare;
        let auto = |a: &GridLine, z: &GridLine| *a == GridLine::Auto && *z == GridLine::Auto;
        let span = |l: &[GridTrack]| crate::flex::placement(&GridLine::Span(own_span(l)));
        if takes[0] {
            if auto(&r.grid_column_start, &r.grid_column_end) {
                style.grid_column.start = span(&r.grid_template_columns);
            }
            style.size.width = taffy::Dimension::auto();
            style.min_size.width = taffy::LengthPercentageAuto::length(0.0);
            style.max_size.width = taffy::LengthPercentageAuto::auto();
            style.justify_self = Some(taffy::AlignItems::STRETCH);
            for m in [&mut style.margin.left, &mut style.margin.right] {
                if m.is_auto() {
                    *m = taffy::LengthPercentageAuto::length(0.0);
                }
            }
            style.aspect_ratio = None;
        }
        if takes[1] {
            if auto(&r.grid_row_start, &r.grid_row_end) {
                style.grid_row.start = span(&r.grid_template_rows);
            }
            style.size.height = taffy::Dimension::auto();
            style.min_size.height = taffy::LengthPercentageAuto::length(0.0);
            style.max_size.height = taffy::LengthPercentageAuto::auto();
            style.align_self = Some(taffy::AlignItems::STRETCH);
            for m in [&mut style.margin.top, &mut style.margin.bottom] {
                if m.is_auto() {
                    *m = taffy::LengthPercentageAuto::length(0.0);
                }
            }
            style.aspect_ratio = None;
        }
    }

    /// Runs `taffy` on items without any size to find out where they go.
    pub fn find_slots(
        &mut self,
        id: u32,
        style: &Style,
        items: &Items,
        input: LayoutInput,
        own: Option<&Shared>,
    ) -> Found {
        let mut empty = Items::default();
        let areas = [0, 1].map(|axis| match own {
            Some(_) => areas_of(style, axis),
            None => Areas::new(),
        });
        for (_, s) in items.iter() {
            let mut s = Style {
                grid_row: s.grid_row.clone(),
                grid_column: s.grid_column.clone(),
                ..Style::DEFAULT
            };
            if let Some(l) = own.and_then(|o| o.columns.as_ref()) {
                keep_inside(&mut s.grid_column, l, &areas[0]);
            }
            if let Some(l) = own.and_then(|o| o.rows.as_ref()) {
                keep_inside(&mut s.grid_row, l, &areas[1]);
            }
            empty.push(NONE, s);
        }
        self.capture(id, style.clone(), empty, input)
    }

    /// Prepares a grid that contains subgrids or is one: gives subgrids their
    /// tracks and adds what their items need to `items`. With `widths` only
    /// the columns matter.
    pub fn prepare_subgrids(
        &mut self,
        id: u32,
        style: &mut Style,
        items: &mut Items,
        input: LayoutInput,
        widths: bool,
    ) -> bool {
        let list: Vec<u32> = items.iter().map(|i| i.0).filter(|i| *i < GHOSTS).collect();
        let subs: Vec<(usize, u32, [bool; 2])> = (list.iter().enumerate())
            .map(|(i, &c)| (i, c, self.takes(c)))
            .filter(|s| s.2 != [false; 2])
            .collect();
        let own = self.shared(id).cloned();
        if subs.is_empty() && own.is_none() {
            return false;
        }
        let input = LayoutInput {
            run_mode: taffy::RunMode::PerformLayout,
            ..input
        };
        let lanes = is_lanes(self.st(id));
        let mut found = Found::default();
        if let Some(own) = own.as_deref().filter(|_| lanes) {
            let k = lanes_are_rows(self.st(id)) as usize;
            let areas = areas_of(style, k);
            items.pin(|_, s| match (k, &own.columns, &own.rows) {
                (0, Some(l), _) => keep_inside(&mut s.grid_column, l, &areas),
                (1, _, Some(l)) => keep_inside(&mut s.grid_row, l, &areas),
                _ => {}
            });
        }
        if !lanes {
            found = self.find_slots(id, style, items, input, own.as_deref());
            if let Some(own) = &own {
                // There are no implicit tracks to be had.
                let cut = |axis: &Axis, at: &mut (usize, usize)| {
                    let (a, z) = (axis.before, axis.before + axis.explicit);
                    at.1 = at.1.clamp(a + 1, z.max(a + 1));
                    at.0 = at.0.clamp(a, at.1 - 1);
                };
                for s in &mut found.slots {
                    if own.columns.is_some() {
                        cut(&found.columns, &mut s.columns);
                    }
                    if own.rows.is_some() {
                        cut(&found.rows, &mut s.rows);
                    }
                }
            }
            items.pin(|i, s| {
                let Some(at) = found.slots.get(i) else { return };
                let line = |a: &Axis, at: (usize, usize)| Line {
                    start: a.line(at.0),
                    end: a.line(at.1),
                };
                s.grid_row = line(&found.rows, at.rows);
                s.grid_column = line(&found.columns, at.columns);
            });
        }
        if subs.is_empty() {
            return false;
        }
        for &(i, c, takes) in &subs {
            // How many rows there are matters for its width.
            let rows = found.slots.get(i).filter(|_| takes[1]).map(|s| {
                let n = self.most_lines(c, 1, s.rows.1 - s.rows.0);
                let names = own_names(&self.st(c).rare.grid_template_rows, n);
                Lines {
                    sizes: vec![0.0; n],
                    gap: 0.0,
                    names,
                }
            });
            self.share(
                c,
                Shared {
                    columns: None,
                    rows,
                },
            );
        }
        let rows = lanes && lanes_are_rows(self.st(id));
        if lanes {
            self.prepare_lanes(id, style, items, input, widths, &subs, rows);
            return true;
        }
        if subs.iter().any(|s| s.2[0]) {
            let mut ghosts = Ghosts::new();
            for &(i, c, takes) in &subs {
                if takes[0] {
                    self.column_ghosts(c, found.slots[i], Ends::default(), None, &mut ghosts);
                }
            }
            for (g, at) in ghosts {
                self.haunt(g, at, &found.columns, 0, items);
            }
            if widths && !subs.iter().any(|s| s.2[1]) {
                return true;
            }
            let at = self.capture(id, style.clone(), items.clone(), input);
            for &(i, c, takes) in &subs {
                if takes[0] {
                    let columns = self.lines_of(id, c, &at.columns, found.slots[i].columns, 0);
                    let rows = self.shared(c).and_then(|s| s.rows.clone());
                    self.share(
                        c,
                        Shared {
                            columns: Some(columns),
                            rows,
                        },
                    );
                }
            }
        }
        if !subs.iter().any(|s| s.2[1]) {
            return true;
        }
        // The widths of the subgrids, for the heights inside.
        self.capture(id, style.clone(), items.clone(), input);
        let mut ghosts = Ghosts::new();
        for &(i, c, takes) in &subs {
            if takes[1] {
                self.row_ghosts(c, found.slots[i], Ends::default(), &mut ghosts);
            }
        }
        for (g, at) in ghosts {
            self.haunt(g, at, &found.rows, 1, items);
        }
        let at = self.capture(id, style.clone(), items.clone(), input);
        for &(i, c, takes) in &subs {
            if takes[1] {
                let rows = self.lines_of(id, c, &at.rows, found.slots[i].rows, 1);
                let columns = self.shared(c).and_then(|s| s.columns.clone());
                self.share(
                    c,
                    Shared {
                        columns,
                        rows: Some(rows),
                    },
                );
            }
        }
        true
    }

    /// The same for lanes, where it is not known in advance in which track an
    /// item is.
    #[allow(clippy::too_many_arguments)]
    fn prepare_lanes(
        &mut self,
        id: u32,
        style: &mut Style,
        items: &mut Items,
        input: LayoutInput,
        widths: bool,
        subs: &[(usize, u32, [bool; 2])],
        rows: bool,
    ) {
        let k = rows as usize;
        let subs: Vec<_> = subs.iter().filter(|s| s.2[k]).collect();
        if subs.is_empty() {
            return;
        }
        let first = self.capture(id, style.clone(), items.clone(), input);
        let axis = |f: &Found| {
            if rows {
                f.rows.clone()
            } else {
                f.columns.clone()
            }
        };
        let at = axis(&first);
        let mut with = items.clone();
        // Those that count in every track, of all subgrids: there can be many
        // subgrids, and many tracks.
        let mut free = Ghosts::new();
        for &&(i, c, _) in &subs {
            let own = if rows {
                first.slots[i].rows
            } else {
                first.slots[i].columns
            };
            let at_own = match rows {
                true => Slot {
                    rows: own,
                    columns: (0, 1),
                },
                false => Slot {
                    columns: own,
                    rows: (0, 1),
                },
            };
            let mut ghosts = Ghosts::new();
            match rows {
                true => self.row_ghosts(c, at_own, Ends::default(), &mut ghosts),
                false => self.column_ghosts(c, at_own, Ends::default(), None, &mut ghosts),
            }
            // Without a place of its own it counts in every one, and so does
            // what is in it.
            if self.is_free(c, k) {
                largest(&ghosts, &mut free);
                continue;
            }
            for (g, slot) in ghosts {
                self.haunt(g, slot, &at, k, &mut with);
            }
        }
        for (g, slot) in everywhere(&free, at.tracks.len()) {
            self.haunt(g, slot, &at, k, &mut with);
        }
        if widths && !rows {
            *items = with;
            return;
        }
        let sized = axis(&self.capture(id, style.clone(), with, input));
        // The sizes stay, whatever the items are without the stand-ins.
        let sizes: Vec<f32> = (sized.tracks.iter())
            .map(|t| (t.end - t.start).abs())
            .collect();
        let tracks = template_of(&sizes);
        let names = self.names_of(id, &sized, (0, sizes.len()), k);
        if rows {
            (style.grid_template_rows, style.grid_template_row_names) = (tracks, names);
        } else {
            (
                style.grid_template_columns,
                style.grid_template_column_names,
            ) = (tracks, names);
        }
        style.grid_template_areas = None;
        items.pin(|i, s| {
            let Some(slot) = first.slots.get(i) else {
                return;
            };
            let (line, at) = match rows {
                true => (&mut s.grid_row, slot.rows),
                false => (&mut s.grid_column, slot.columns),
            };
            let to = |v: usize| line_at(v as i32 + 1);
            let free = |l: &taffy::GridPlacement<Name>| {
                use taffy::GridPlacement as At;
                matches!(l, At::Auto | At::Span(_) | At::NamedSpan(..))
            };
            if !free(&line.start) || !free(&line.end) {
                *line = Line {
                    start: to(at.0),
                    end: to(at.1),
                };
            }
        });
        // Where a subgrid ends up depends on the heights, and these on where
        // it is.
        let mut last = Vec::new();
        for _ in 0..3 {
            let now = self.capture(id, style.clone(), items.clone(), input);
            let at = Axis {
                tracks: axis(&now).tracks,
                ..sized.clone()
            };
            let slots: Vec<_> = (subs.iter())
                .map(|s| {
                    if rows {
                        now.slots[s.0].rows
                    } else {
                        now.slots[s.0].columns
                    }
                })
                .collect();
            if slots == last {
                break;
            }
            for (&&(_, c, _), slot) in subs.iter().zip(&slots) {
                let lines = Some(self.lines_of(id, c, &at, *slot, k));
                let new = match rows {
                    true => Shared {
                        columns: None,
                        rows: lines,
                    },
                    false => Shared {
                        columns: lines,
                        rows: None,
                    },
                };
                self.share(c, new);
            }
            last = slots;
        }
    }

    /// Margins, borders and padding of a subgrid at the start and end of its
    /// own columns or rows.
    fn ends(&self, id: u32, axis: usize) -> Ends {
        let (m, e) = (self.margins(id, 0.0), self.edges(id, 0.0));
        let sides = [
            m[0] + e.top(),
            m[1] + e.right(),
            m[2] + e.bottom(),
            m[3] + e.left(),
        ];
        match (axis, self.st(id).text.direction) {
            (1, _) => Ends(sides[0], sides[2]),
            (_, Direction::Ltr) => Ends(sides[3], sides[1]),
            (_, Direction::Rtl) => Ends(sides[1], sides[3]),
        }
    }

    /// The gap of a subgrid next to one of the grid around it.
    fn own_gap(&self, id: u32, axis: usize, around: f32, basis: f32) -> f32 {
        let r = &self.st(id).rare;
        let (gap, normal) = match axis {
            0 => (&r.column_gap, r.column_gap_normal),
            _ => (&r.row_gap, r.row_gap_normal),
        };
        match normal {
            true => around,
            false => finite(gap.resolve(basis)).max(0.0),
        }
    }

    fn mirrored(&self, id: u32, axis: usize) -> bool {
        let parent = self.t.b(id).parent;
        axis == 0 && self.st(id).text.direction != self.st(parent).text.direction
    }

    /// The names of the lines in `at` in the grid `outer`, with those of areas.
    fn names_of(&self, outer: u32, axis: &Axis, at: (usize, usize), k: usize) -> Vec<Vec<Name>> {
        let r = &self.st(outer).rare;
        let mut names: Vec<Vec<Name>> = (at.0..=at.1)
            .map(|i| axis.names.get(i).cloned().unwrap_or_default())
            .collect();
        let areas = r.grid_template_areas.iter().flat_map(|a| &a.areas);
        let areas = areas.filter(|a| a.name.len() <= MAX_NAME);
        for a in areas.take(MAX_AREAS) {
            let (s, e) = match k {
                0 => (a.column_start, a.column_end),
                _ => (a.row_start, a.row_end),
            };
            let place = |l: u32| (l as usize - 1 + axis.before).clamp(at.0, at.1) - at.0;
            let (s, e) = (place(s.max(1)), place(e.max(1)));
            if s < e {
                names[s].push(format!("{}-start", a.name).into());
                names[e].push(format!("{}-end", a.name).into());
            }
        }
        names
    }

    /// The lines of `axis` between the ones in `at`, as the subgrid `id` of
    /// the grid `outer` sees them.
    fn lines_of(
        &mut self,
        outer: u32,
        id: u32,
        axis: &Axis,
        at: (usize, usize),
        k: usize,
    ) -> Lines {
        let (n, end) = (self.most_lines(id, k, at.1 - at.0), at.1);
        let at = (at.0, at.0 + n);
        let mut sizes: Vec<f32> = (at.0..at.1)
            .map(|i| axis.tracks.get(i).map_or(0.0, |t| (t.end - t.start).abs()))
            .collect();
        if let (true, Some(size)) = (at.1 < end, sizes.last_mut()) {
            // The last one goes on to the end, in either direction.
            if let (Some(a), Some(z)) = (axis.tracks.get(at.1 - 1), axis.tracks.get(end - 1)) {
                *size = (z.end - a.start).max(a.end - z.start);
            }
        }
        let gaps: Vec<f32> = (at.0..at.1 - 1).map(|i| axis.gap(i)).collect();
        let around = gaps.iter().copied().fold(0.0, f32::max);
        let around = if gaps.is_empty() {
            self.gap_of(outer, k)
        } else {
            around
        };
        // Once the parent tracks are known, percentages refer to the
        // content box of the subgrid, before changing its gutters.
        let ends = self.ends(id, k);
        let span = sizes.iter().sum::<f32>() + gaps.iter().sum::<f32>();
        let basis = (span - ends.0 - ends.1).max(0.0);
        let gap = self.own_gap(id, k, around, basis);
        for (i, g) in gaps.iter().enumerate() {
            sizes[i] -= (gap - g) / 2.0;
            sizes[i + 1] -= (gap - g) / 2.0;
        }
        let mut names = self.names_of(outer, axis, at, k);
        let r = &self.st(id).rare;
        let own = match k {
            0 => [&r.grid_column_start, &r.grid_column_end],
            _ => [&r.grid_row_start, &r.grid_row_end],
        };
        let by_line = |l: &&GridLine| matches!(l, GridLine::Line(_) | GridLine::Named(..));
        if is_lanes(self.st(outer)) && !own.iter().any(by_line) {
            // Where it is depends on what is in it, so it has no such names.
            names = own_names(&[], n);
        }
        if self.mirrored(id, k) {
            sizes.reverse();
            names.reverse();
        }
        if let Some(s) = sizes.first_mut() {
            *s -= ends.0;
        }
        if let Some(s) = sizes.last_mut() {
            *s -= ends.1;
        }
        let r = &self.st(id).rare;
        let own = match k {
            0 => &r.grid_template_columns,
            _ => &r.grid_template_rows,
        };
        for (all, own) in names.iter_mut().zip(own_names(own, n)) {
            let mut left = usize::MAX;
            add_names(all, &own, &mut left);
        }
        // Less than nothing where the gap is wider than the track, so that all
        // of them together are as wide as outside.
        Lines {
            sizes: sizes.into_iter().map(finite).collect(),
            gap,
            names,
        }
    }

    /// The gap of a grid, which for a subgrid is that of the grid around it
    /// if it does not set one.
    fn gap_of(&self, id: u32, axis: usize) -> f32 {
        let around = match self.takes(id)[axis] {
            true => self.gap_of(self.t.b(id).parent, axis),
            false => 0.0,
        };
        self.own_gap(id, axis, around, 0.0)
    }

    /// The gap between the tracks that a subgrid takes, wherever they are from.
    fn real_gap(&self, mut id: u32, axis: usize) -> f32 {
        while self.takes(id)[axis] {
            id = self.t.b(id).parent;
        }
        self.gap_of(id, axis)
    }

    /// The room that the gaps of a subgrid take from the tracks on both sides,
    /// beyond the gaps that are there.
    fn wider(&self, id: u32, axis: usize) -> f32 {
        (self.gap_of(id, axis) - self.real_gap(id, axis)) / 2.0
    }

    /// Where the items of the subgrid `id` are, whose own place is `at`:
    /// their boxes and slots in its grid, and the room they need beside them.
    fn inner_slots(
        &mut self,
        id: u32,
        at: Slot,
        ends: Ends,
        axis: usize,
    ) -> Vec<(u32, Slot, Ends)> {
        let takes = self.takes(id);
        let blank = |n: usize| Lines {
            sizes: vec![0.0; n],
            gap: 0.0,
            names: own_names(&[], n),
        };
        let mut shared = Shared::default();
        let r = self.st(id).rare.clone();
        if takes[0] {
            let n = at.columns.1 - at.columns.0;
            let names = own_names(&r.grid_template_columns, n);
            shared.columns = Some(Lines { names, ..blank(n) });
        }
        if takes[1] {
            let n = at.rows.1 - at.rows.0;
            let names = own_names(&r.grid_template_rows, n);
            shared.rows = Some(Lines { names, ..blank(n) });
        }
        // Real lines have the names from outside too.
        if let Some(real) = self.shared(id) {
            for (to, from) in [
                (&mut shared.columns, &real.columns),
                (&mut shared.rows, &real.rows),
            ] {
                if let (Some(to), Some(from)) = (to, from) {
                    let lines = to.names.len();
                    to.names = from.names.clone();
                    to.names.resize(lines, Vec::new());
                }
            }
        }
        let list = self.flex_items(id);
        let mut items = Items::default();
        for &c in &list {
            let mut s = self.item_style(c, true, None, None);
            self.subgrid_span(c, &mut s);
            items.push(c, s);
        }
        let e = self.edges(id, 0.0);
        let style = self.container_with(id, None, None, &e, Some(&shared));
        let input = LayoutInput {
            run_mode: taffy::RunMode::PerformLayout,
            available_space: taffy::Size {
                width: taffy::AvailableSpace::MaxContent,
                height: taffy::AvailableSpace::MaxContent,
            },
            ..LayoutInput::HIDDEN
        };
        let input = LayoutInput {
            axis: taffy::RequestedAxis::Both,
            ..input
        };
        let lanes = is_lanes(self.st(id));
        let found = match lanes {
            true => self.capture(id, style, items, input),
            false => self.find_slots(id, &style, &items, input, Some(&shared)),
        };
        let own = self.ends(id, axis);
        let more = self.wider(id, axis);
        let mirrored = self.mirrored(id, axis);
        // The most room that an item without a place needs beside it.
        let most = |span: usize, whole: (usize, usize)| {
            let last = (whole.1 - whole.0).max(1).saturating_sub(span);
            (0..=last)
                .map(|p| {
                    let start = if p == 0 { own.0 + ends.0 } else { more };
                    let end = if p == last { own.1 + ends.1 } else { more };
                    Ends(start, end)
                })
                .reduce(|a, b| if b.0 + b.1 > a.0 + a.1 { b } else { a })
        };
        let along = lanes && lanes_are_rows(self.st(id)) == (axis == 1);
        let mut out = Vec::new();
        let mut all: Vec<_> = list
            .iter()
            .copied()
            .zip(found.slots.iter().copied())
            .collect();
        if along {
            // Where lanes put an item is only known when all have a size.
            for (&c, slot) in list.iter().zip(&found.slots) {
                let own = if axis == 0 { slot.columns } else { slot.rows };
                let (n, span) = (found.axis(axis).tracks.len(), own.1 - own.0);
                if !self.is_free(c, axis) || n > 64 {
                    continue;
                }
                for p in (0..=n.saturating_sub(span)).filter(|p| *p != own.0) {
                    let mut s = *slot;
                    *if axis == 0 {
                        &mut s.columns
                    } else {
                        &mut s.rows
                    } = (p, p + span);
                    all.push((c, s));
                }
            }
        }
        for (c, mut s) in all {
            let (mine, before, whole) = match axis {
                0 => (&mut s.columns, found.columns.before, at.columns),
                _ => (&mut s.rows, found.rows.before, at.rows),
            };
            let n = (whole.1 - whole.0).max(1);
            let a = mine.0.saturating_sub(before).min(n - 1);
            let z = mine.1.saturating_sub(before).clamp(a + 1, n);
            let mut beside = Ends(
                if a == 0 { own.0 } else { more },
                if z == n { own.1 } else { more },
            );
            let (mut a, mut z) = (a, z);
            if mirrored {
                (a, z) = (n - z, n - a);
                beside = Ends(beside.1, beside.0);
            }
            beside.0 += if a == 0 { ends.0 } else { 0.0 };
            beside.1 += if z == n { ends.1 } else { 0.0 };
            if along && self.is_free(c, axis) {
                beside = most(z - a, whole).unwrap_or(beside);
            }
            *mine = (whole.0 + a, whole.0 + z);
            // Along the other axis only how many tracks there are matters.
            let (other, whole, before) = match axis {
                0 => (&mut s.rows, at.rows, found.rows.before),
                _ => (&mut s.columns, at.columns, found.columns.before),
            };
            if takes[1 - axis] {
                let n = (whole.1 - whole.0).max(1);
                let a = other.0.saturating_sub(before).min(n - 1);
                let z = other.1.saturating_sub(before).clamp(a + 1, n);
                *other = (whole.0 + a, whole.0 + z);
            }
            out.push((c, s, beside));
        }
        out
    }

    /// Stand-ins for a subgrid without items: its edges are in the first and
    /// the last track. Its gaps are only beside items (CSS Grid 2 section 9).
    fn bare(&self, id: u32, at: (usize, usize), ends: Ends, axis: usize, to: &mut Ghosts) {
        let own = self.ends(id, axis);
        let around = self.st(self.t.b(id).parent);
        // In lanes that it may be anywhere in, gaps count for all tracks.
        let anywhere =
            is_lanes(around) && lanes_are_rows(around) == (axis == 1) && self.is_free(id, axis);
        let more = if anywhere { self.wider(id, axis) } else { 0.0 };
        let need = |i: usize| {
            let first = if i == at.0 { own.0 + ends.0 } else { more };
            let last = if i + 1 == at.1 { own.1 + ends.1 } else { more };
            first + last
        };
        let most = (at.0..at.1).map(need).fold(0.0, f32::max);
        for i in at.0..at.1 {
            let v = if anywhere { most } else { need(i) };
            let ghost = match axis {
                0 => Ghost {
                    min: v,
                    max: v,
                    height: 0.0,
                    shrinks: false,
                },
                _ => Ghost {
                    min: 0.0,
                    max: 0.0,
                    height: v,
                    shrinks: false,
                },
            };
            if v > 0.0 {
                to.push((ghost, (i, i + 1)));
            }
        }
    }

    /// Adds stand-ins for the items of a subgrid to the grid that has the
    /// columns. `heights` are the rows it takes, as far as they are known.
    fn column_ghosts(
        &mut self,
        id: u32,
        at: Slot,
        ends: Ends,
        heights: Option<&Heights>,
        to: &mut Ghosts,
    ) {
        let n = at.columns.1 - at.columns.0;
        if self.most_lines(id, 0, n) < n {
            // There are too many. The items take the room that there is.
            return;
        }
        self.bare(id, at.columns, ends, 0, to);
        let slots = self.inner_slots(id, at, ends, 0);
        let rows = match self.t.turns {
            true => self.known_rows(id, heights),
            false => None,
        };
        for (c, slot, beside) in slots {
            if self.takes(c)[0] {
                let rows = rows.as_ref().and_then(|r| r.part(slot.rows));
                self.column_ghosts(c, slot, beside, rows.as_ref(), to);
                continue;
            }
            let height = rows.as_ref().map_or(0.0, |r| r.sum(slot.rows));
            let (min, max) = match height > 0.0 && self.crosses(c) {
                true => {
                    let (m, e) = (self.margins(c, 0.0), self.edges(c, 0.0));
                    let high = (height - m[0] - m[2]).max(0.0);
                    match self.turned_width(c, Some(height), Some(high), &e) {
                        Some(w) => (w + m[1] + m[3], w + m[1] + m[3]),
                        None => self.contribution(c),
                    }
                }
                false => self.contribution(c),
            };
            let more = beside.0 + beside.1;
            let ghost = Ghost {
                min: min + more,
                max: max + more,
                height: 0.0,
                shrinks: crate::finish::scrolls(self.st(c)),
            };
            to.push((ghost, slot.columns));
        }
    }

    /// The rows of a subgrid if they do not depend on its items. `around` are
    /// the ones it takes, or just the one it fills.
    fn known_rows(&mut self, id: u32, around: Option<&Heights>) -> Option<Heights> {
        let e = self.edges(id, 0.0);
        let r = &self.st(id).rare;
        if self.takes(id)[1] {
            let mut rows = around?.clone();
            rows.0[0] -= e.top();
            *rows.0.last_mut()? -= e.bottom();
            return Some(rows);
        }
        if is_lanes(self.st(id)) || r.grid_template_rows.is_empty() {
            return None;
        }
        let h = self.heights(id, None, &e).0;
        let h = h.or(around.map(|a| a.sum((0, a.0.len()))));
        let inner = h.map(|h| (h - e.y()).max(0.0));
        let fixed = |t: &GridTrack| match t {
            GridTrack::Size(TrackSize::Breadth(b)) => match b {
                TrackBreadth::Length(_) => true,
                TrackBreadth::Fr(_) => h.is_some(),
                _ => false,
            },
            GridTrack::LineNames(_) => true,
            _ => false,
        };
        let known = r.grid_template_rows.iter().all(|t| match t {
            GridTrack::Repeat(_, l) => l.iter().all(fixed),
            t => fixed(t),
        });
        if !known {
            return None;
        }
        let style = self.container_with(id, None, inner, &e, None);
        let mut input = LayoutInput {
            run_mode: taffy::RunMode::PerformLayout,
            axis: taffy::RequestedAxis::Both,
            ..LayoutInput::HIDDEN
        };
        input.known_dimensions.height = h;
        input.available_space.height = match h {
            Some(h) => taffy::AvailableSpace::Definite(h),
            None => taffy::AvailableSpace::MaxContent,
        };
        let rows = self.capture(id, style, Items::default(), input).rows;
        let sizes = rows.tracks.iter().map(|t| (t.end - t.start).abs());
        Some(Heights(sizes.collect(), rows.gap(0))).filter(|r| !r.0.is_empty())
    }

    /// The same for rows. The subgrid already has its width.
    fn row_ghosts(&mut self, id: u32, at: Slot, ends: Ends, to: &mut Ghosts) {
        let n = at.rows.1 - at.rows.0;
        if self.most_lines(id, 1, n) < n {
            return;
        }
        self.bare(id, at.rows, ends, 1, to);
        let slots = self.inner_slots(id, at, ends, 1);
        // Its items at the heights they have by themselves.
        let w = self.t.b(id).w;
        self.loose = true;
        self.layout_flex(id, w, None, (0.0, f32::INFINITY), w, false);
        self.loose = false;
        let cw = (w - self.edges(id, w).x()).max(0.0);
        for (c, slot, beside) in slots {
            if self.takes(c)[1] {
                self.row_ghosts(c, slot, beside, to);
                continue;
            }
            let m = self.margins(c, cw);
            let height = self.t.b(c).h + m[0] + m[2] + beside.0 + beside.1;
            let shrinks = crate::finish::scrolls(self.st(c));
            to.push((
                Ghost {
                    min: 0.0,
                    max: 0.0,
                    height,
                    shrinks,
                },
                slot.rows,
            ));
        }
    }

    fn haunt(&self, ghost: Ghost, at: (usize, usize), axis: &Axis, k: usize, to: &mut Items) {
        let line = |at: (usize, usize)| Line {
            start: axis.line(at.0),
            end: axis.line(at.1),
        };
        let mut s = Style {
            align_self: Some(crate::flex::items(Align::Start)),
            justify_self: Some(crate::flex::items(Align::Start)),
            ..Style::DEFAULT
        };
        if ghost.shrinks {
            s.overflow = taffy::Point {
                x: taffy::Overflow::Hidden,
                y: taffy::Overflow::Hidden,
            };
        }
        // Its place in the other axis does not matter, as long as it has one
        // that exists.
        let other = Line {
            start: taffy::GridPlacement::Line(1.into()),
            end: taffy::GridPlacement::Auto,
        };
        (s.grid_column, s.grid_row) = match k {
            0 => (line(at), other),
            _ => (other, line(at)),
        };
        to.push_ghost(ghost, s);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stand_ins_everywhere() {
        let ghost = |min: f32| Ghost {
            min,
            max: min,
            height: 0.0,
            shrinks: false,
        };
        let mut all = Ghosts::new();
        largest(&vec![(ghost(1.0), (0, 1)), (ghost(5.0), (2, 4))], &mut all);
        largest(&vec![(ghost(3.0), (7, 8)), (ghost(4.0), (0, 2))], &mut all);
        let at = |g: &Ghosts| -> Vec<_> { g.iter().map(|g| (g.0.min, g.1)).collect() };
        assert_eq!(at(&all), [(3.0, (0, 1)), (5.0, (2, 4))]);
        let some = everywhere(&all, 3);
        let want = [
            (3.0, (0, 1)),
            (3.0, (1, 2)),
            (3.0, (2, 3)),
            (5.0, (0, 2)),
            (5.0, (1, 3)),
        ];
        assert_eq!(at(&some), want);
        // Spans times tracks have a limit.
        let many: Ghosts = (1..=1_000).map(|n| (ghost(1.0), (0, n))).collect();
        for tracks in [1, 100, 10_000, 30_000] {
            let n = everywhere(&many, tracks).len();
            assert!(n <= MAX_STAND_INS.max(tracks), "{tracks}: {n}");
        }
    }
}
