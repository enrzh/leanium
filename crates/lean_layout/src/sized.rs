//! `calc-size()`: sizes made of other sizes (CSS Values 5 section 10).
//!
//! What such a size is made of is found like any other: at once for lengths,
//! from the room or the content sizes for widths, and once the content has its
//! place for heights. In the calculation it is the size of the box that
//! `box-sizing` names.

use lean_style::{ComputedStyle, LengthPercentage, Size as Dim, SizeBasis};

use crate::boxes::Kind;
use crate::engine::{finite, Edges, Engine};

/// What such a size needs that is not known from the style.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Waits {
    /// The size that `auto` stands for.
    Auto,
    /// A size of the content.
    Content,
    /// The room around.
    Stretch,
}

/// What a `calc-size()` waits for if percentages are of something `definite`
/// or not; `None` for all other sizes and those that are known.
#[inline(always)]
pub fn waits(s: &Dim, definite: bool) -> Option<Waits> {
    match s {
        Dim::Length(LengthPercentage::Calc(_)) => waits_for(s, definite),
        _ => None,
    }
}

#[inline(never)]
fn waits_for(s: &Dim, definite: bool) -> Option<Waits> {
    match s.calc_size()?.basis() {
        SizeBasis::Any => None,
        SizeBasis::Content => Some(Waits::Content),
        SizeBasis::Size(s) => match s {
            Dim::Auto | Dim::None => Some(Waits::Auto),
            Dim::MinContent | Dim::MaxContent | Dim::FitContent => Some(Waits::Content),
            Dim::Stretch => Some(Waits::Stretch),
            Dim::Length(l) => (l.has_percent() && !definite).then_some(Waits::Auto),
        },
    }
}

/// Whether a size is `auto` or made of that.
#[inline]
pub fn is_auto(s: &Dim) -> bool {
    match s {
        Dim::Auto => true,
        Dim::Length(_) => waits(s, true) == Some(Waits::Auto),
        _ => false,
    }
}

/// Whether the style has a height that comes from that of the content.
#[inline(always)]
pub fn has_height(st: &ComputedStyle) -> bool {
    let l = &st.layout;
    let is = |s: &Dim| match s {
        Dim::Length(LengthPercentage::Calc(_)) => s.calc_size().is_some(),
        _ => false,
    };
    is(&l.height) || is(&l.min_height) || is(&l.max_height)
}

impl Engine<'_> {
    /// Edges of a box to the left and right or above and below, and how much
    /// of them are scrollbars.
    fn around(&self, id: u32, e: &Edges, side: usize) -> (f32, f32) {
        let bars = crate::finish::gutter(self.t, id, self.st(id));
        let halves = self.outer_halves(id);
        match side {
            0 => (e.x() + halves[1] + halves[3], bars[1] + bars[3]),
            _ => (e.y() + halves[0] + halves[2], bars[0] + bars[2]),
        }
    }

    /// The border box size that `s` makes of one, for a width if `side` is 0
    /// and a height if it is 1. Other sizes stay what they are.
    pub fn sized(
        &self,
        id: u32,
        s: &Dim,
        outer: f32,
        basis: Option<f32>,
        e: &Edges,
        side: usize,
    ) -> f32 {
        let Some(c) = s.calc_size() else {
            return outer;
        };
        let st = self.st(id);
        let (edges, bars) = self.around(id, e, side);
        let inner = match st.layout.box_sizing {
            lean_style::BoxSizing::ContentBox => (outer - edges + bars).max(0.0),
            lean_style::BoxSizing::BorderBox => outer,
        };
        let v = match basis {
            Some(b) => c.resolve(inner, b),
            None => c.resolve_open(inner),
        };
        Self::border_box(st, finite(v), edges, bars)
    }

    /// The border box width of a `calc-size()`.
    #[cold]
    pub fn calculated_width(
        &mut self,
        id: u32,
        s: &Dim,
        basis: Option<f32>,
        avail: f32,
        e: &Edges,
    ) -> Option<f32> {
        let of = s.calc_size()?.basis();
        let outer = match (waits(s, basis.is_some()), of) {
            (None, _) => 0.0,
            (Some(Waits::Auto | Waits::Content), _) if self.t.b(id).kind == Kind::Replaced => {
                // Its content sizes are those with the width.
                self.ignore = 1;
                self.replaced_size(id, basis, None, avail).0
            }
            (Some(Waits::Auto), _) => match self.crosses(id) {
                true => {
                    let high = self.known_heights(id, e).0;
                    self.turned_width(id, None, high, e)?
                }
                false => self.auto_width(id, avail, e),
            },
            (_, SizeBasis::Size(of)) => self.width_value(id, of, basis, avail, e)?,
            _ => self.content_sizes_in(id, e).1,
        };
        Some(self.sized(id, s, outer, basis, e, 0))
    }

    fn auto_width(&mut self, id: u32, avail: f32, e: &Edges) -> f32 {
        if !self.shrinks(id) {
            return avail;
        }
        let (min, max) = self.content_sizes_in(id, e);
        max.min(avail.max(min))
    }

    /// The narrowest and the widest border box that a `calc-size()` leads to,
    /// from those of the content, if it is not the same everywhere.
    pub fn calculated_sizes(&self, id: u32, s: &Dim, own: (f32, f32), e: &Edges) -> (f32, f32) {
        let (min, max) = match s.calc_size().map(|c| c.basis()) {
            Some(SizeBasis::Size(Dim::MinContent)) => (own.0, own.0),
            Some(SizeBasis::Size(Dim::MaxContent)) => (own.1, own.1),
            _ => own,
        };
        let of = |v| self.sized(id, s, v, None, e, 0);
        (of(min), of(max))
    }

    /// A height that can be told before the content has its place, although
    /// it is made of a keyword.
    #[cold]
    pub fn calculated_height(
        &self,
        id: u32,
        s: &Dim,
        basis: Option<f32>,
        e: &Edges,
        least: bool,
    ) -> Option<f32> {
        let of = match waits(s, basis.is_some())? {
            Waits::Content => return None,
            Waits::Stretch => self.stretched_height(id, &Dim::Stretch, basis, e),
            Waits::Auto => None,
        };
        // The least size is nothing if it is `auto`.
        let of = of.or(least.then(|| e.y()))?;
        Some(self.sized(id, s, of, basis, e, 1))
    }

    /// The border box height of a box whose content makes it `content` high,
    /// if some of its heights depend on that. `given` is its height if that is
    /// known, and `limits` are those that are.
    pub fn height_by_content(
        &self,
        id: u32,
        given: Option<f32>,
        content: f32,
        limits: (f32, f32),
        basis: Option<f32>,
        e: &Edges,
    ) -> f32 {
        let st = self.st(id);
        let l = &st.layout;
        // With an `aspect-ratio`, the content is what `auto` is at least.
        let grows = st.rare.aspect_ratio.ratio.is_some()
            && is_auto(&l.height)
            && !self.t.b(id).has(crate::boxes::CLIP);
        let of = |s: &Dim| match s {
            Dim::MinContent | Dim::MaxContent | Dim::FitContent => given.map(|_| content),
            _ => (waits(s, basis.is_some()) == Some(Waits::Content))
                .then(|| self.sized(id, s, content, basis, e, 1)),
        };
        let h = given.unwrap_or_else(|| match waits(&l.height, basis.is_some()) {
            Some(_) => self.sized(id, &l.height, content, basis, e, 1),
            None => content,
        });
        let most = limits.1.min(of(&l.max_height).unwrap_or(f32::INFINITY));
        let h = h.min(most);
        let least = match waits(&l.min_height, basis.is_some()) {
            Some(Waits::Auto) if grows => {
                self.sized(id, &l.min_height, content.min(most), basis, e, 1)
            }
            // As without any.
            None if grows && l.min_height == Dim::Auto => content.min(most),
            _ => of(&l.min_height).unwrap_or(0.0),
        };
        h.max(limits.0).max(least)
    }

    /// Gives such sizes of replaced content the length that they stand for if
    /// it is `own` large without them.
    #[allow(clippy::too_many_arguments)]
    #[cold]
    pub fn replace_waiting<const N: usize>(
        &self,
        sizes: [&mut Dim; N],
        id: u32,
        own: f32,
        basis: Option<f32>,
        room: f32,
        e: &Edges,
        side: usize,
    ) {
        for s in sizes {
            let of = match waits(s, basis.is_some()) {
                None => continue,
                Some(Waits::Stretch) => room,
                Some(_) => own,
            };
            let outer = self.sized(id, s, of, basis, e, side);
            let (edges, bars) = self.around(id, e, side);
            let v = match self.st(id).layout.box_sizing {
                lean_style::BoxSizing::ContentBox => outer - edges + bars,
                lean_style::BoxSizing::BorderBox => outer,
            };
            *s = Dim::Length(LengthPercentage::Px(v.max(0.0)));
        }
    }
}
