//! Baseline alignment of grid items beyond what `taffy` has: last baselines,
//! `justify-self`, and items whose lines cross those of the grid.
//!
//! As in CSS Box Alignment 3, section 9.3: items that share a row or column
//! get a margin that brings their baselines onto one line, and are then
//! aligned to its start or end.

use lean_style::{Align, Direction, FlexDirection, FlexWrap, LengthOrAuto, Size, TextOrientation};
use taffy::{AlignItems, LayoutInput, LengthPercentageAuto};

use crate::boxes::*;
use crate::engine::{Cb, Engine};
use crate::flex::{Items, Style, GHOSTS};
use crate::subgrid::{is_lanes, lanes_are_rows, Slot};
use crate::turn::Turn;

/// An item that takes part along one axis.
struct Member {
    /// Its place among the items.
    index: usize,
    /// The track it shares, and whether all are moved to its start.
    group: (usize, bool),
    /// From that end of its margin box to the baseline.
    distance: f32,
}

impl Engine<'_> {
    /// How an item is aligned to a baseline along an axis: the last one?
    fn to_baseline(&self, id: u32, axis: usize) -> Option<bool> {
        let r = &self.st(id).rare;
        let parent = self.t.b(id).parent;
        let justify = axis == 0 && self.t.b(parent).kind == Kind::Grid;
        let own = if justify {
            r.justify_self
        } else {
            r.align_self
        };
        let own = match own {
            Align::Auto => {
                let r = &self.st(parent).rare;
                if justify {
                    r.justify_items
                } else {
                    r.align_items
                }
            }
            a => a,
        };
        match own.safety().0 {
            Align::Baseline => Some(false),
            Align::LastBaseline => Some(true),
            _ => None,
        }
    }

    /// Whether `taffy` cannot align this item.
    pub fn odd_baseline(&self, id: u32) -> bool {
        self.to_baseline(id, 0).is_some()
            || match self.to_baseline(id, 1) {
                None => false,
                Some(last) => last || self.t.turns && self.holds_turned(id),
            }
    }

    /// The same for a flex container with a single line, whose lines cross it
    /// along `axis`.
    pub fn odd_flex_baseline(&self, id: u32, axis: usize) -> bool {
        match self.to_baseline(id, axis) {
            None => false,
            Some(last) => axis == 0 || last || self.t.turns && self.holds_turned(id),
        }
    }

    /// The axis along which the items of a flex container can share a
    /// baseline, if all of them are in one line.
    pub fn flex_cross_axis(&self, id: u32) -> Option<usize> {
        let r = &self.st(id).rare;
        let row = matches!(
            r.flex_direction,
            FlexDirection::Row | FlexDirection::RowReverse
        );
        (r.flex_wrap == FlexWrap::Nowrap).then_some(row as usize)
    }

    /// Does this for the items of a flex container with one line.
    pub fn align_odd_flex(
        &mut self,
        id: u32,
        axis: usize,
        style: &Style,
        items: &mut Items,
        input: LayoutInput,
    ) -> Option<(u32, f32)> {
        if axis == 1 {
            self.measure_flex(id, style.clone(), items.clone(), input);
        }
        self.align_baselines(axis, |_| Some((0, 1)), items);
        let (c, last) = self.lead_of_flex(id, false)?;
        let (v, start) = self.baseline_of(c, 1, last);
        Some((c, if start { v } else { self.t.b(c).h - v }))
    }

    /// The last baseline of a flex container that is laid out.
    fn last_in_flex(&mut self, id: u32) -> Option<f32> {
        let (c, last) = self.lead_of_flex(id, true)?;
        let b = *self.t.b(c);
        let (v, start) = self.baseline_of(c, 1, last);
        Some(b.y + if start { v } else { b.h - v })
    }

    /// The item of a flex container that is laid out which has the container's
    /// first or last baseline, and which one of its own that is: one that
    /// shares a baseline in the line at that end, or the one at the end.
    pub fn lead_of_flex(&self, id: u32, last: bool) -> Option<(u32, bool)> {
        let r = &self.st(id).rare;
        let row = matches!(
            r.flex_direction,
            FlexDirection::Row | FlexDirection::RowReverse
        );
        let back = matches!(
            r.flex_direction,
            FlexDirection::RowReverse | FlexDirection::ColumnReverse
        );
        let up = matches!(
            r.flex_wrap,
            FlexWrap::WrapReverse | FlexWrap::BalanceReverse
        );
        let rtl = row && self.st(id).text.direction == Direction::Rtl;
        let mut list = self.flex_items(id);
        list.retain(|c| !self.collapsed(*c));
        if r.flex_wrap != FlexWrap::Nowrap {
            // A line ends where the next item is further back.
            let at = |c: u32| {
                let b = self.t.b(c);
                if row {
                    (b.x, b.y)
                } else {
                    (b.y, b.x)
                }
            };
            let ends = |a: u32, b: u32| {
                let (a, b) = (at(a), at(b));
                let on = if back != rtl { a.0 - b.0 } else { b.0 - a.0 };
                on < 0.0 || on == 0.0 && a.1 != b.1
            };
            let cuts = 1..list.len();
            let mut cuts = cuts.filter(|&i| ends(list[i - 1], list[i]));
            list = match last != up {
                false => list[..cuts.next().unwrap_or(list.len())].to_vec(),
                true => list[cuts.next_back().unwrap_or(0)..].to_vec(),
            };
        }
        if back != last {
            list.reverse();
        }
        let list: Vec<_> = list.into_iter().map(|c| (c, row)).collect();
        self.lead_of(&list, last)
    }

    /// The box among those at one end that has the baseline there; the first
    /// one is at the very end. Only some share the other baseline there.
    fn lead_of(&self, list: &[(u32, bool)], last: bool) -> Option<(u32, bool)> {
        let on = |to: bool| {
            let mut found = list.iter().filter(|c| c.1);
            let c = found.find(|c| self.to_baseline(c.0, 1) == Some(to));
            c.map(|c| (c.0, to))
        };
        on(last)
            .or_else(|| on(!last))
            .or(list.first().map(|c| (c.0, last)))
    }

    /// The items of lanes that are at the end of a track: only they have to do
    /// with the last baseline.
    fn ends_of_lanes(&self, id: u32, list: &[u32]) -> Vec<u32> {
        let tracks = self.t.grids.get(&id).map(|t| &*t.0);
        let Some(crate::boxes::Tracks::Lanes(info)) = tracks else {
            return list.to_vec();
        };
        let w = self.t.b(id).w - self.edges(id, 0.0).x();
        // The place and number of the lowest item in each track. The margin
        // edge counts: what is pulled over another item still comes after it.
        let mut low = vec![(f32::NEG_INFINITY, NONE); info.tracks.positions.len()];
        for (&c, at) in list.iter().zip(&info.items) {
            let y = self.t.b(c).y - self.margins(c, w)[0];
            let from = (at.start as usize).saturating_sub(1);
            for l in low.iter_mut().take((at.end as usize).max(1) - 1).skip(from) {
                if y > l.0 - 0.01 {
                    *l = (y, c);
                }
            }
        }
        let mut ends: Vec<u32> = low.into_iter().map(|l| l.1).collect();
        ends.retain(|c| *c != NONE);
        ends.dedup();
        ends
    }

    fn holds_turned(&self, id: u32) -> bool {
        let st = self.st(id);
        Turn::around(st) != Turn::None || self.crosses(id)
    }

    /// Where the first or last baseline in an item is along an axis: the
    /// distance from the start or end of its border box, and whether it is
    /// the start of the grid's axis.
    fn line_of(&mut self, id: u32, axis: usize, last: bool) -> Option<(f32, bool)> {
        let e = self.edges(id, 0.0);
        let b = *self.t.b(id);
        let (around, inside) = (Turn::around(self.st(id)), Turn::inside(self.st(id)));
        let crossing = self.crosses(id);
        if crossing && axis == 0 && b.first != NONE {
            let (h, min, max) = self.heights(id, None, &e);
            let long = self.crossing_length(id, h, (min, max), None, &e);
            let own = &self.st(id).layout.width;
            let w = self.width_value(id, &own.clone(), None, 0.0, &e);
            let high = w.map(|w| (w - e.x()).max(0.0));
            let cb = Cb { w: long, h: None };
            let laid = self.layout_root(b.first, long, high, cb, false);
            self.forget(id);
            let m = around.back().concat(&inside.matrix());
            // The direction in which its lines follow each other.
            let forward = m.c > 0.0;
            let line = if last { laid.last } else { laid.first };
            if let Some(v) = line {
                let v = if last { laid.h - v } else { v };
                let start = forward != last;
                let edge = if start { e.left() } else { e.right() };
                return Some((v + edge, start));
            }
        }
        let turned = crate::build::turned_content(&b, self.styles);
        if axis == 1 && !crossing && turned && b.first != NONE {
            let (w, h) = ((b.w - e.x()).max(0.0), (b.h - e.y()).max(0.0));
            let laid = self.layout_root(b.first, w, Some(h), Cb { w, h: None }, false);
            self.forget(id);
            let forward = around.back().concat(&inside.matrix()).d > 0.0;
            if let Some(v) = if last { laid.last } else { laid.first } {
                let v = if last { h - v } else { v };
                let start = forward != last;
                return Some((v + if start { e.top() } else { e.bottom() }, start));
            }
        } else if axis == 1 && !crossing {
            // The height of a table is that without its captions.
            let h = (b.kind != Kind::Table).then_some(b.h);
            // A result that is only remembered does not say where the items are.
            let placed = last && matches!(b.kind, Kind::Grid | Kind::Flex);
            let laid = self.layout_root(id, b.w, h, Cb { w: b.w, h: None }, placed);
            let line = match last {
                true if b.kind == Kind::Grid => self.last_in_grid(id).or(laid.last),
                true if b.kind == Kind::Flex => self.last_in_flex(id).or(laid.last),
                true => laid.last,
                false => laid.first,
            };
            if let Some(v) = line {
                // Boxes that scroll have none outside of them.
                let v = if b.has(CLIP) {
                    v.clamp(0.0, b.h.max(0.0))
                } else {
                    v
                };
                return Some((if last { b.h - v } else { v }, !last));
            }
        }
        None
    }

    /// The same, or what counts as its baseline if there is none in it.
    fn baseline_of(&mut self, id: u32, axis: usize, last: bool) -> (f32, bool) {
        if let Some(found) = self.line_of(id, axis, last) {
            return found;
        }
        let b = *self.t.b(id);
        let around = Turn::around(self.st(id));
        let size = match axis {
            0 => match self.st(id).layout.width {
                Size::Length(_) => self.outer_sizes(id).1,
                _ => self.contribution(id).1 - self.margins(id, 0.0)[1] - self.margins(id, 0.0)[3],
            },
            _ => b.h,
        };
        // Without one it is an edge of the box, or its middle where the lines
        // of the container are vertical and hold upright text.
        let outer = self.st(b.parent);
        let middle = Turn::inside(outer) != Turn::None
            && outer.text.text_orientation == TextOrientation::Mixed;
        let from_start = match (axis, around) {
            _ if middle => size / 2.0,
            (0, Turn::None) | (0, Turn::Up) | (1, Turn::LeftRight) => 0.0,
            _ => size,
        };
        (if last { size - from_start } else { from_start }, !last)
    }

    /// The last baseline of a grid that is laid out: that of its last row.
    fn last_in_grid(&mut self, id: u32) -> Option<f32> {
        if self.crosses(id) {
            return None;
        }
        let list = self.flex_items(id);
        if is_lanes(self.st(id)) {
            // Lanes end anywhere: the lowest line of the items at their ends,
            // or else what stands for one.
            let ends = match lanes_are_rows(self.st(id)) {
                true => list,
                false => self.ends_of_lanes(id, &list),
            };
            let (mut low, mut edge) = (None::<f32>, None::<f32>);
            for c in ends {
                let line = self.line_of(c, 1, true);
                let (v, start) = line.unwrap_or_else(|| self.baseline_of(c, 1, true));
                let b = self.t.b(c);
                let v = b.y + if start { v } else { b.h - v };
                let to = if line.is_some() { &mut low } else { &mut edge };
                *to = Some(to.map_or(v, |l| l.max(v)));
            }
            return low.or(edge);
        }
        let mut items = Items::default();
        for &c in &list {
            let mut s = self.item_style(c, true, None, None);
            self.subgrid_span(c, &mut s);
            items.push(c, s);
        }
        let shared = self.shared(id).cloned();
        let e = self.edges(id, 0.0);
        let (w, h) = (self.t.b(id).w - e.x(), self.t.b(id).h - e.y());
        let style = self.container_with(id, Some(w), Some(h), &e, shared.as_deref());
        let input = LayoutInput {
            run_mode: taffy::RunMode::PerformLayout,
            axis: taffy::RequestedAxis::Both,
            available_space: taffy::Size {
                width: taffy::AvailableSpace::Definite(w + e.x()),
                height: taffy::AvailableSpace::MaxContent,
            },
            ..LayoutInput::HIDDEN
        };
        let found = self.find_slots(id, &style, &items, input, shared.as_deref());
        let end = found.slots.iter().map(|s| s.rows.1).max()?;
        let row = list
            .iter()
            .zip(&found.slots)
            .filter(|(_, s)| s.rows.1 == end);
        let row = row.rev().map(|(c, s)| {
            (
                *c,
                s.rows.0 + 1 == end || self.to_baseline(*c, 1) == Some(true),
            )
        });
        let row: Vec<_> = row.collect();
        let (c, last) = self.lead_of(&row, true)?;
        let b = *self.t.b(c);
        let (v, start) = self.baseline_of(c, 1, last);
        Some(b.y + if start { v } else { b.h - v })
    }

    /// Moves items to common baselines. `at` has the first and last track of
    /// each along `axis`. For rows, their widths have to be known.
    pub fn align_baselines(
        &mut self,
        axis: usize,
        at: impl Fn(usize) -> Option<(usize, usize)>,
        items: &mut Items,
    ) -> bool {
        let list: Vec<u32> = items.iter().map(|i| i.0).filter(|i| *i < GHOSTS).collect();
        let mut all: Vec<Member> = Vec::new();
        for (index, &c) in list.iter().enumerate() {
            let (Some(last), Some(at)) = (self.to_baseline(c, axis), at(index)) else {
                continue;
            };
            let l = &self.st(c).layout;
            let (a, z) = match axis {
                0 => (&l.margin_left, &l.margin_right),
                _ => (&l.margin_top, &l.margin_bottom),
            };
            if self.takes(c)[axis] || *a == LengthOrAuto::Auto || *z == LengthOrAuto::Auto {
                continue;
            }
            let m = self.margins(c, 0.0);
            let (mut distance, start) = self.baseline_of(c, axis, last);
            distance += match (axis, start) {
                (0, true) => m[3],
                (0, false) => m[1],
                (_, true) => m[0],
                _ => m[2],
            };
            let track = if start { at.0 } else { at.1 - 1 };
            all.push(Member {
                index,
                group: (track, start),
                distance,
            });
        }
        if all.is_empty() {
            return false;
        }
        let mut most = std::collections::HashMap::new();
        for m in &all {
            let v = most.entry(m.group).or_insert(m.distance);
            *v = m.distance.max(*v);
        }
        let mut next = all.iter().peekable();
        let edges: Vec<[f32; 4]> = all
            .iter()
            .map(|m| self.margins(list[m.index], 0.0))
            .collect();
        let rtl = list.first().is_some_and(|c| {
            let parent = self.t.b(*c).parent;
            self.st(parent).text.direction == Direction::Rtl
        });
        let mut k = 0;
        items.pin(|i, s: &mut Style| {
            let Some(m) = next.next_if(|m| m.index == i) else {
                return;
            };
            let own = edges[k];
            k += 1;
            let shim = most[&m.group] - m.distance;
            let start = m.group.1;
            let side = match (axis, start) {
                (0, true) => (&mut s.margin.left, own[3]),
                (0, false) => (&mut s.margin.right, own[1]),
                (_, true) => (&mut s.margin.top, own[0]),
                _ => (&mut s.margin.bottom, own[2]),
            };
            *side.0 = LengthPercentageAuto::length(side.1 + shim);
            let to = match start != (axis == 0 && rtl) {
                true => AlignItems::START,
                false => AlignItems::END,
            };
            match axis {
                0 => s.justify_self = Some(to),
                _ => s.align_self = Some(to),
            }
        });
        true
    }

    /// Does this for all items of a grid. Returns the item with the
    /// baseline of the grid and how far that is from its top.
    pub fn align_odd(
        &mut self,
        id: u32,
        style: &Style,
        items: &mut Items,
        input: LayoutInput,
        widths: bool,
    ) -> Option<(u32, f32)> {
        let input = LayoutInput {
            run_mode: taffy::RunMode::PerformLayout,
            ..input
        };
        if is_lanes(self.st(id)) {
            // Items share a baseline in their lane only.
            let axis = lanes_are_rows(self.st(id)) as usize;
            if axis == 0 || !widths {
                let found = self.capture(id, style.clone(), items.clone(), input);
                let at = |s: &Slot| if axis == 0 { s.columns } else { s.rows };
                self.align_baselines(axis, |i| found.slots.get(i).map(at), items);
            }
            return None;
        }
        let found = self.find_slots(id, style, items, input, None);
        self.align_baselines(0, |i| found.slots.get(i).map(|s| s.columns), items);
        if widths {
            return None;
        }
        // Sizes without stretching, for the baselines in each row.
        self.capture(id, style.clone(), items.clone(), input);
        self.align_baselines(1, |i| found.slots.get(i).map(|s| s.rows), items);
        let first = found.slots.iter().map(|s| s.rows.0).min()?;
        let list: Vec<u32> = items.iter().map(|i| i.0).collect();
        let row =
            (list.iter().zip(&found.slots)).filter(|(c, s)| s.rows.0 == first && **c < GHOSTS);
        let row = row.map(|(c, s)| {
            let here = s.rows.1 == first + 1 || self.to_baseline(*c, 1) == Some(false);
            (*c, here)
        });
        let row: Vec<_> = row.collect();
        let (c, last) = self.lead_of(&row, false)?;
        let (v, start) = self.baseline_of(c, 1, last);
        Some((c, if start { v } else { self.t.b(c).h - v }))
    }
}
