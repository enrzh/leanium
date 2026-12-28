//! Values between two others, and sums of them (CSS Values 4, "Combining
//! Values", and the parts of other modules about their own types).
//!
//! `None` always means that there is nothing in between: the value flips
//! halfway, and a sum is just the upper value.
//!
//! Transforms are those of [`TransformOp`]. Everything about them is in
//! [`transforms`] and below: functions of the same kind are matched there in
//! [`step`], and the rest goes through [`Parts`]. For 3D, both get more kinds.

use std::rc::Rc;

use crate::more::{
    self, FloatShape, FontSetting, HyphenLimits, ImageSide, ImageSides, ImageSlice, OffsetPath,
};
use crate::parse::{self, finite, from_oklab, to_lp, to_oklab};
use crate::properties::{PropertyId as P, Value};
use crate::space::Transforms;
use crate::values::*;

/// What to do with two values.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Op {
    /// The value at this place between them; may be outside of 0 to 1.
    Mix(f64),
    /// The second one on top of the first.
    Add,
    /// The same, with functions of a kind added up.
    Accumulate,
}

/// How to combine colours.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Blend {
    pub op: Op,
    /// The element's `color`.
    pub current: Rgba,
    /// Go through Oklab instead of sRGB.
    pub oklab: bool,
    /// Sizes of the content change to lengths and back
    /// (`interpolate-size: allow-keywords`).
    pub keywords: bool,
}

/// Items of lists that have to be repeated up to a common length.
const MAX_REPEATED: usize = 256;
/// Terms of a calculation, which grow when values between others are the start
/// of the next change.
pub(crate) const MAX_TERMS: usize = 64;

impl Blend {
    pub fn num(self, a: f32, b: f32) -> f32 {
        let (a, b) = (f64::from(a), f64::from(b));
        finite(match self.op {
            Op::Mix(t) => a + (b - a) * t,
            Op::Add | Op::Accumulate => a + b,
        } as f32)
    }

    /// The same for numbers that change nothing when they are 1.
    pub fn factor(self, a: f32, b: f32) -> f32 {
        match self.op {
            Op::Mix(_) => self.num(a, b),
            Op::Add => finite(a * b),
            Op::Accumulate => finite(a + b - 1.0),
        }
    }

    fn positive(self, a: f32, b: f32) -> f32 {
        self.num(a, b).max(0.0)
    }

    pub fn whole(self, a: i64, b: i64) -> i64 {
        let v = match self.op {
            Op::Mix(t) => a as f64 + (b - a) as f64 * t,
            Op::Add | Op::Accumulate => (a + b) as f64,
        };
        // Halves go up, also those that an easing hits only nearly.
        ((v + 0.5 + 1e-5).floor()).clamp(-2_147_483_648.0, 2_147_483_647.0) as i64
    }

    fn weights(self) -> (f32, f32) {
        match self.op {
            Op::Mix(t) => (finite((1.0 - t) as f32), finite(t as f32)),
            Op::Add | Op::Accumulate => (1.0, 1.0),
        }
    }

    pub fn is_mix(self) -> bool {
        matches!(self.op, Op::Mix(_))
    }

    pub fn length(self, a: &LengthPercentage, b: &LengthPercentage) -> Option<LengthPercentage> {
        use LengthPercentage::*;
        Some(match (a, b) {
            (Px(a), Px(b)) => Px(self.num(*a, *b)),
            (Percent(a), Percent(b)) => Percent(self.num(*a, *b)),
            _ => {
                let node = |l: &LengthPercentage| match l {
                    Px(v) => CalcNode::Linear {
                        px: *v,
                        percent: 0.0,
                    },
                    Percent(v) => CalcNode::Linear {
                        px: 0.0,
                        percent: *v,
                    },
                    Calc(n) => (**n).clone(),
                };
                if terms(a) + terms(b) > MAX_TERMS {
                    return None;
                }
                match (node(a), node(b)) {
                    (CalcNode::Within(..), _) | (_, CalcNode::Within(..)) => return None,
                    (
                        CalcNode::Linear { px, percent },
                        CalcNode::Linear {
                            px: px2,
                            percent: percent2,
                        },
                    ) => {
                        let (px, percent) = (self.num(px, px2), self.num(percent, percent2));
                        match px {
                            0.0 => Percent(percent),
                            _ => Calc(Rc::new(CalcNode::Linear { px, percent })),
                        }
                    }
                    (a, b) => {
                        let (x, y) = self.weights();
                        to_lp(CalcNode::Sum(vec![parse::scale(a, x), parse::scale(b, y)]))
                    }
                }
            }
        })
    }

    /// The same for lengths that are not negative. What layout resolves is
    /// clamped there.
    fn length_up(self, a: &LengthPercentage, b: &LengthPercentage) -> Option<LengthPercentage> {
        Some(match self.length(a, b)? {
            LengthPercentage::Px(v) => LengthPercentage::Px(v.max(0.0)),
            LengthPercentage::Percent(v) => LengthPercentage::Percent(v.max(0.0)),
            LengthPercentage::Calc(n) => match *n {
                CalcNode::Linear { px, percent } if px <= 0.0 && percent <= 0.0 => {
                    LengthPercentage::Percent(0.0)
                }
                _ => LengthPercentage::Calc(n),
            },
        })
    }

    fn auto(self, a: &LengthOrAuto, b: &LengthOrAuto) -> Option<LengthOrAuto> {
        match (a, b) {
            (LengthOrAuto::Length(a), LengthOrAuto::Length(b)) => {
                self.length(a, b).map(LengthOrAuto::Length)
            }
            _ => None,
        }
    }

    fn auto_up(self, a: &LengthOrAuto, b: &LengthOrAuto) -> Option<LengthOrAuto> {
        match (a, b) {
            (LengthOrAuto::Length(a), LengthOrAuto::Length(b)) => {
                self.length_up(a, b).map(LengthOrAuto::Length)
            }
            _ => None,
        }
    }

    fn size(self, a: &Size, b: &Size) -> Option<Size> {
        if let (Some((f, a)), Some((g, b))) = (a.within(), b.within()) {
            let inner = self.length_up(a, b).filter(|_| f == g)?;
            let node = CalcNode::Within(f, inner);
            return Some(Size::Length(LengthPercentage::Calc(Rc::new(node))));
        }
        let is_calc = a.calc_size().is_some() || b.calc_size().is_some();
        match (a, b) {
            (Size::Length(a), Size::Length(b)) if !is_calc => {
                self.length_up(a, b).map(Size::Length)
            }
            _ => self.calc_sizes(basis_of(a)?, basis_of(b)?),
        }
    }

    /// Between two sizes of which one is not a plain length.
    fn calc_sizes(self, a: SizeBasis, b: SizeBasis) -> Option<Size> {
        let calc = |s: &SizeBasis| matches!(s, SizeBasis::Size(s) if s.calc_size().is_some());
        let is_length = |s: &SizeBasis| matches!(s, SizeBasis::Size(Size::Length(_)));
        // Percentages may stand for `auto`, so a keyword does not go with them.
        let is_part = |s: &SizeBasis| match s {
            SizeBasis::Size(s) => s.calc_size().is_some_and(CalcSize::is_part),
            _ => false,
        };
        let parts = is_part(&a) || is_part(&b);
        // Two keywords have nothing in between.
        if !(calc(&a) || calc(&b)) && !(self.keywords && is_length(&a) != is_length(&b)) {
            return None;
        }
        // The percentage stays the basis, since `auto` may take its place.
        let plain = |s: &SizeBasis| match s {
            SizeBasis::Size(s) => match s.calc_size()?.parts() {
                (SizeBasis::Size(Size::Length(l)), CalcNode::Basis) => Some(l.clone()),
                _ => None,
            },
            _ => None,
        };
        if let (true, Some(a), Some(b)) = (parts, plain(&a), plain(&b)) {
            if a.sized().is_none() && b.sized().is_none() {
                let basis = SizeBasis::Size(Size::Length(self.length(&a, &b)?));
                let node = CalcNode::Sized(Box::new(CalcSize::new(basis, CalcNode::Basis)));
                return Some(Size::Length(LengthPercentage::Calc(Rc::new(node))));
            }
        }
        let flat = |s| CalcSize::new(s, CalcNode::Basis).flat();
        let (a, b) = (flat(a)?, flat(b)?);
        let ((of, a), (other, b)) = (a.parts(), b.parts());
        let basis = match (of, other) {
            (SizeBasis::Any, SizeBasis::Any) => of,
            (SizeBasis::Any, _) if !parts => other,
            (_, SizeBasis::Any) if !parts => of,
            _ if of == other => of,
            _ => return None,
        };
        let lp = |n: &CalcNode| LengthPercentage::Calc(Rc::new(n.clone()));
        let value = self.length(&lp(a), &lp(b))?.node();
        let node = CalcNode::Sized(Box::new(CalcSize::new(basis.clone(), value)));
        Some(Size::Length(LengthPercentage::Calc(Rc::new(node))))
    }

    /// The same for `flex-basis`.
    fn flex_basis(self, a: &FlexBasis, b: &FlexBasis) -> Option<FlexBasis> {
        let basis = |b: &FlexBasis| match b {
            FlexBasis::Auto => Some(SizeBasis::Size(Size::Auto)),
            FlexBasis::Content => Some(SizeBasis::Content),
            FlexBasis::Length(l) => Some(SizeBasis::Size(Size::Length(l.clone()))),
            FlexBasis::Size(s) => basis_of(s),
        };
        let size = match (a, b) {
            (FlexBasis::Length(a), FlexBasis::Length(b)) => {
                return self.length_up(a, b).map(FlexBasis::Length)
            }
            (FlexBasis::Size(a), FlexBasis::Size(b)) => self.size(a, b)?,
            _ => self.calc_sizes(basis(a)?, basis(b)?)?,
        };
        Some(FlexBasis::Size(Rc::new(size)))
    }

    pub fn rgba(self, a: Rgba, b: Rgba) -> Rgba {
        if a == b && self.is_mix() {
            return a;
        }
        let alpha = |c: Rgba| f32::from(c.a) / 255.0;
        let (x, y) = (alpha(a), alpha(b));
        let sum = self.num(x, y);
        if sum <= 0.0 {
            return Rgba::TRANSPARENT;
        }
        let by = sum.min(1.0);
        let part = |v: f32, w: f32| self.num(v * x, w * y) / by;
        if self.oklab {
            // Without a colour of its own, transparent takes the other one.
            let (mut u, mut v) = (to_oklab(a), to_oklab(b));
            if a.a == 0 {
                u = v;
            } else if b.a == 0 {
                v = u;
            }
            return from_oklab([0, 1, 2].map(|i| part(u[i], v[i])), sum);
        }
        // Half of a step goes up, also if the clock is a hair before it.
        let byte = |v: f32| (v.clamp(0.0, 255.0) + 0.501).floor() as u8;
        let part = |v: u8, w: u8| byte(part(f32::from(v), f32::from(w)));
        Rgba {
            r: part(a.r, b.r),
            g: part(a.g, b.g),
            b: part(a.b, b.b),
            a: byte(sum * 255.0),
        }
    }

    fn color(self, a: Color, b: Color) -> Color {
        if a == b && self.is_mix() {
            return a;
        }
        Color::Rgba(self.rgba(a.resolve(self.current), b.resolve(self.current)))
    }

    fn position(self, a: &Position2D, b: &Position2D) -> Option<Position2D> {
        Some(Position2D {
            x: self.length(&a.x, &b.x)?,
            y: self.length(&a.y, &b.y)?,
        })
    }

    fn corner(self, a: &CornerRadius, b: &CornerRadius) -> Option<CornerRadius> {
        Some(CornerRadius {
            x: self.length_up(&a.x, &b.x)?,
            y: self.length_up(&a.y, &b.y)?,
        })
    }

    fn background_size(self, a: &BackgroundSize, b: &BackgroundSize) -> Option<BackgroundSize> {
        match (a, b) {
            (BackgroundSize::Size(a, b), BackgroundSize::Size(c, d)) => {
                let one = |a: &LengthOrAuto, b: &LengthOrAuto| match (a, b) {
                    (LengthOrAuto::Auto, LengthOrAuto::Auto) => Some(LengthOrAuto::Auto),
                    _ => self.auto_up(a, b),
                };
                Some(BackgroundSize::Size(one(a, c)?, one(b, d)?))
            }
            (a, b) => (a == b).then(|| a.clone()),
        }
    }

    /// Lists that repeat; an empty one is one with the initial value.
    fn repeated<T: Clone>(
        self,
        a: &List<T>,
        b: &List<T>,
        initial: T,
        one: impl Fn(&T, &T) -> Option<T>,
    ) -> Option<List<T>> {
        if a.is_empty() && b.is_empty() {
            return Some(List::EMPTY);
        }
        let initial = [initial];
        let or = |l| -> &[T] {
            let l: &List<T> = l;
            match l.is_empty() {
                true => &initial,
                false => l,
            }
        };
        let (a, b) = (or(a), or(b));
        let mut n = a.len();
        while n % b.len() != 0 {
            n += a.len();
            if n > MAX_REPEATED {
                return None;
            }
        }
        let all = (0..n).map(|i| one(&a[i % a.len()], &b[i % b.len()]));
        all.collect::<Option<Vec<T>>>().map(Into::into)
    }

    fn shadows(self, a: &List<Shadow>, b: &List<Shadow>) -> Option<List<Shadow>> {
        if self.op == Op::Add {
            return Some(join(a, b));
        }
        let none = |like: &Shadow| Shadow {
            x: 0.0,
            y: 0.0,
            blur: 0.0,
            spread: 0.0,
            color: Color::TRANSPARENT,
            inset: like.inset,
        };
        let n = a.len().max(b.len());
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let (a, b) = match (a.get(i), b.get(i)) {
                (Some(a), Some(b)) => (*a, *b),
                (Some(a), None) => (*a, none(a)),
                (None, Some(b)) => (none(b), *b),
                (None, None) => break,
            };
            if a.inset != b.inset {
                return None;
            }
            out.push(Shadow {
                x: self.num(a.x, b.x),
                y: self.num(a.y, b.y),
                blur: self.positive(a.blur, b.blur),
                spread: self.num(a.spread, b.spread),
                color: self.color(a.color, b.color),
                inset: a.inset,
            });
        }
        Some(out.into())
    }

    fn filters(
        self,
        a: &List<FilterFunction>,
        b: &List<FilterFunction>,
    ) -> Option<List<FilterFunction>> {
        use FilterFunction::*;
        if a.iter().chain(b.iter()).any(|f| *f == Url) {
            return None;
        }
        if self.op == Op::Add {
            return Some(join(a, b));
        }
        let none = |like: &FilterFunction| match like {
            Blur(_) => Blur(0.0),
            DropShadow { .. } => DropShadow {
                x: 0.0,
                y: 0.0,
                blur: 0.0,
                color: Color::TRANSPARENT,
            },
            Brightness(_) => Brightness(1.0),
            Contrast(_) => Contrast(1.0),
            Grayscale(_) => Grayscale(0.0),
            HueRotate(_) => HueRotate(0.0),
            Invert(_) => Invert(0.0),
            Opacity(_) => Opacity(1.0),
            Saturate(_) => Saturate(1.0),
            Sepia(_) => Sepia(0.0),
            Url => Url,
        };
        // Amounts that change nothing at 1.
        let one = |a: f32, b: f32| match self.op {
            Op::Mix(_) => self.positive(a, b),
            // Clamped at the end, in [`Op::Mix`].
            _ => finite(a + b - 1.0),
        };
        let part = |a: f32, b: f32| match self.op {
            Op::Mix(_) => self.num(a, b).clamp(0.0, 1.0),
            _ => self.num(a, b),
        };
        let n = a.len().max(b.len());
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let (a, b) = match (a.get(i), b.get(i)) {
                (Some(a), Some(b)) => (*a, *b),
                (Some(a), None) => (*a, none(a)),
                (None, Some(b)) => (none(b), *b),
                (None, None) => break,
            };
            out.push(match (a, b) {
                (Blur(a), Blur(b)) => Blur(self.positive(a, b)),
                (
                    DropShadow { x, y, blur, color },
                    DropShadow {
                        x: x2,
                        y: y2,
                        blur: blur2,
                        color: color2,
                    },
                ) => DropShadow {
                    x: self.num(x, x2),
                    y: self.num(y, y2),
                    blur: self.positive(blur, blur2),
                    color: self.color(color, color2),
                },
                (Brightness(a), Brightness(b)) => Brightness(one(a, b)),
                (Contrast(a), Contrast(b)) => Contrast(one(a, b)),
                (Grayscale(a), Grayscale(b)) => Grayscale(part(a, b)),
                (HueRotate(a), HueRotate(b)) => HueRotate(self.num(a, b)),
                (Invert(a), Invert(b)) => Invert(part(a, b)),
                (Opacity(a), Opacity(b)) if self.is_mix() => Opacity(one(a, b).min(1.0)),
                (Opacity(a), Opacity(b)) => Opacity(one(a, b)),
                (Saturate(a), Saturate(b)) => Saturate(one(a, b)),
                (Sepia(a), Sepia(b)) => Sepia(part(a, b)),
                _ => return None,
            });
        }
        Some(out.into())
    }

    fn stops(self, a: &[ColorStop], b: &[ColorStop]) -> Option<Vec<ColorStop>> {
        if a.len() != b.len() {
            return None;
        }
        let one = |(a, b): (&ColorStop, &ColorStop)| {
            Some(ColorStop {
                color: self.color(a.color, b.color),
                position: match (&a.position, &b.position) {
                    (Some(a), Some(b)) => Some(self.length(a, b)?),
                    (None, None) => None,
                    _ => return None,
                },
                blend: match (&a.blend, &b.blend) {
                    (None, None) => None,
                    (Some(a), Some(b)) if a == b => Some(a.clone()),
                    (Some(a), Some(b))
                        if a.space == b.space
                            && a.hint == b.hint
                            && a.colors.len() == b.colors.len() =>
                    {
                        let colors = a
                            .colors
                            .iter()
                            .zip(&b.colors)
                            .map(|(a, b)| self.color(*a, *b));
                        Some(Rc::new(crate::values::Blend {
                            dependent: None,
                            colors: colors.collect(),
                            hint: a.hint.clone(),
                            space: a.space.clone(),
                        }))
                    }
                    _ => return None,
                },
            })
        };
        a.iter().zip(b).map(one).collect()
    }

    /// Gradients of the same kind with as many stops (CSS Images 4).
    fn image(self, a: &BackgroundImage, b: &BackgroundImage) -> Option<BackgroundImage> {
        use crate::values::BackgroundImage::{ConicGradient, LinearGradient, RadialGradient};
        if !self.is_mix() {
            return None;
        }
        if a == b {
            return Some(a.clone());
        }
        Some(match (a, b) {
            (LinearGradient(a), LinearGradient(b)) if a.repeating == b.repeating => {
                LinearGradient(Rc::new(crate::values::LinearGradient {
                    direction: match (a.direction, b.direction) {
                        (GradientDirection::Angle(a), GradientDirection::Angle(b)) => {
                            GradientDirection::Angle(self.num(a, b))
                        }
                        (a, b) if a == b => a,
                        _ => return None,
                    },
                    stops: self.stops(&a.stops, &b.stops)?,
                    repeating: a.repeating,
                }))
            }
            (RadialGradient(a), RadialGradient(b))
                if a.repeating == b.repeating && a.circle == b.circle =>
            {
                RadialGradient(Rc::new(crate::values::RadialGradient {
                    circle: a.circle,
                    size: match (&a.size, &b.size) {
                        (RadialSize::Radii(a, b), RadialSize::Radii(c, d)) => {
                            RadialSize::Radii(self.length_up(a, c)?, self.length_up(b, d)?)
                        }
                        (a, b) if a == b => a.clone(),
                        _ => return None,
                    },
                    position: self.position(&a.position, &b.position)?,
                    stops: self.stops(&a.stops, &b.stops)?,
                    repeating: a.repeating,
                }))
            }
            (ConicGradient(a), ConicGradient(b)) if a.repeating == b.repeating => {
                ConicGradient(Rc::new(crate::values::ConicGradient {
                    from: self.num(a.from, b.from),
                    position: self.position(&a.position, &b.position)?,
                    stops: self.stops(&a.stops, &b.stops)?,
                    repeating: a.repeating,
                }))
            }
            _ => return None,
        })
    }

    fn images(
        self,
        a: &List<BackgroundImage>,
        b: &List<BackgroundImage>,
    ) -> Option<List<BackgroundImage>> {
        if a.len() != b.len() || a.is_empty() {
            return None;
        }
        let all = a.iter().zip(b.iter()).map(|(a, b)| self.image(a, b));
        all.collect::<Option<Vec<_>>>().map(Into::into)
    }

    fn breadth(self, a: &TrackBreadth, b: &TrackBreadth) -> Option<TrackBreadth> {
        match (a, b) {
            (TrackBreadth::Length(a), TrackBreadth::Length(b)) => {
                self.length_up(a, b).map(TrackBreadth::Length)
            }
            (TrackBreadth::Fr(a), TrackBreadth::Fr(b)) => {
                Some(TrackBreadth::Fr(self.positive(*a, *b)))
            }
            _ => self.flip(a, b),
        }
    }

    fn flip<T: Clone + PartialEq>(self, a: &T, b: &T) -> Option<T> {
        match self.op {
            _ if a == b => Some(a.clone()),
            Op::Mix(t) if t < 0.5 => Some(a.clone()),
            _ => Some(b.clone()),
        }
    }

    fn track(self, a: &TrackSize, b: &TrackSize) -> Option<TrackSize> {
        match (a, b) {
            (TrackSize::Breadth(a), TrackSize::Breadth(b)) => {
                self.breadth(a, b).map(TrackSize::Breadth)
            }
            (TrackSize::MinMax(a, b), TrackSize::MinMax(c, d)) => {
                Some(TrackSize::MinMax(self.breadth(a, c)?, self.breadth(b, d)?))
            }
            (TrackSize::FitContent(a), TrackSize::FitContent(b)) => {
                self.length_up(a, b).map(TrackSize::FitContent)
            }
            _ => self.flip(a, b),
        }
    }

    /// Track lists of the same form (CSS Grid 2, 7.2.4).
    fn tracks(self, a: &List<GridTrack>, b: &List<GridTrack>) -> Option<List<GridTrack>> {
        // Names of lines take no part in it, so they may be left out.
        if a.is_empty() || b.is_empty() {
            return None;
        }
        let sizes = |l: &[GridTrack]| {
            let names = l.iter().filter(|t| matches!(t, GridTrack::LineNames(_)));
            l.len() - names.count()
        };
        if sizes(a) != sizes(b) {
            return None;
        }
        // The names are those of the closer end.
        let near = match self.op {
            Op::Mix(t) if t < 0.5 => a,
            _ => b,
        };
        let is_size = |t: &&GridTrack| !matches!(t, GridTrack::LineNames(_));
        let mut pairs = a.iter().filter(is_size).zip(b.iter().filter(is_size));
        let mut out = Vec::with_capacity(near.len());
        for item in near.iter() {
            if !is_size(&item) {
                out.push(item.clone());
                continue;
            }
            out.push(match pairs.next()? {
                (GridTrack::Size(a), GridTrack::Size(b)) => GridTrack::Size(self.track(a, b)?),
                (GridTrack::Repeat(n, a), GridTrack::Repeat(m, b))
                    if n == m && matches!(n, GridRepeat::Count(_)) =>
                {
                    GridTrack::Repeat(*n, self.tracks(a, b)?)
                }
                _ => return None,
            });
        }
        Some(out.into())
    }

    fn radius(self, a: &ShapeRadius, b: &ShapeRadius) -> Option<ShapeRadius> {
        match (a, b) {
            (ShapeRadius::Length(a), ShapeRadius::Length(b)) => {
                self.length_up(a, b).map(ShapeRadius::Length)
            }
            _ => None,
        }
    }

    fn shape(self, a: &ClipPath, b: &ClipPath) -> Option<ClipPath> {
        Some(match (a, b) {
            (ClipPath::Inset(a, r), ClipPath::Inset(b, s)) => ClipPath::Inset(
                all([0, 1, 2, 3].map(|i| self.length(&a[i], &b[i])))?,
                all([0, 1, 2, 3].map(|i| self.corner(&r[i], &s[i])))?,
            ),
            (ClipPath::Circle(a, p), ClipPath::Circle(b, q)) => {
                ClipPath::Circle(self.radius(a, b)?, self.position(p, q)?)
            }
            (ClipPath::Ellipse(a, p), ClipPath::Ellipse(b, q)) => ClipPath::Ellipse(
                all([0, 1].map(|i| self.radius(&a[i], &b[i])))?,
                self.position(p, q)?,
            ),
            (ClipPath::Polygon(a, r), ClipPath::Polygon(b, s)) if r == s && a.len() == b.len() => {
                let pairs = a.iter().zip(b.iter());
                let points =
                    pairs.map(|(a, b)| Some((self.length(&a.0, &b.0)?, self.length(&a.1, &b.1)?)));
                ClipPath::Polygon(points.collect::<Option<_>>()?, *r)
            }
            (ClipPath::Path(a, r), ClipPath::Path(b, s)) if r == s => {
                ClipPath::Path(self.path(a, b)?.into(), *r)
            }
            _ => return None,
        })
    }

    fn image_sides(self, a: &ImageSides, b: &ImageSides) -> Option<ImageSides> {
        all([0, 1, 2, 3].map(|i| match (&a[i], &b[i]) {
            (ImageSide::Number(a), ImageSide::Number(b)) => {
                Some(ImageSide::Number(self.positive(*a, *b)))
            }
            (ImageSide::Length(a), ImageSide::Length(b)) => {
                self.length_up(a, b).map(ImageSide::Length)
            }
            (ImageSide::Auto, ImageSide::Auto) => Some(ImageSide::Auto),
            _ => None,
        }))
        .map(Into::into)
    }

    /// Two values of `offset-path`.
    fn way(self, a: &OffsetPath, b: &OffsetPath) -> Option<OffsetPath> {
        match (a, b) {
            (OffsetPath::Shape(a, x), OffsetPath::Shape(b, y)) if x == y => {
                self.shape(a, b).map(|s| OffsetPath::Shape(s, *x))
            }
            (
                OffsetPath::Ray {
                    angle,
                    size,
                    contain,
                    at,
                },
                OffsetPath::Ray {
                    angle: to,
                    size: size2,
                    contain: contain2,
                    at: at2,
                },
            ) if size == size2 && contain == contain2 => Some(OffsetPath::Ray {
                angle: self.num(*angle, *to),
                size: *size,
                contain: *contain,
                at: match (at, at2) {
                    (Some(a), Some(b)) => Some(self.position(a, b)?),
                    (None, None) => None,
                    _ => return None,
                },
            }),
            _ => None,
        }
    }

    /// Path data with the same commands.
    fn path(self, a: &str, b: &str) -> Option<String> {
        let (a, b) = (path_steps(a)?, path_steps(b)?);
        if a.len() != b.len() {
            return None;
        }
        let mut out = String::new();
        for ((c, a), (d, b)) in a.iter().zip(&b) {
            if c != d || a.len() != b.len() {
                return None;
            }
            if !out.is_empty() {
                out.push(' ');
            }
            out.push(*c);
            for (i, (a, b)) in a.iter().zip(b).enumerate() {
                let v = match i {
                    // The flags of an arc.
                    3 | 4 if *c == 'A' && self.is_mix() => {
                        let v = self.num(*a, *b);
                        f32::from(v > 0.0)
                    }
                    _ => self.num(*a, *b),
                };
                out.push_str(&format!(" {v}"));
            }
        }
        Some(out)
    }

    /// Two values of the same property.
    pub fn value(self, a: &Value, b: &Value) -> Option<Value> {
        macro_rules! kinds {
            ($($one:expr => $($id:ident)|+;)*) => {
                match (a, b) {
                    $($((Value::$id(a), Value::$id(b)) => {
                        #[allow(clippy::redundant_closure_call)]
                        ($one)(a, b).map(Value::$id)
                    })+)*
                    _ => None,
                }
            };
        }
        let zero = LengthPercentage::ZERO;
        let origin = Position2D {
            x: zero.clone(),
            y: zero,
        };
        let auto = BackgroundSize::Size(LengthOrAuto::Auto, LengthOrAuto::Auto);
        kinds! {
            |a: &f32, b: &f32| Some(self.num(*a, *b)) =>
                LetterSpacing | WordSpacing | OutlineOffset | ScrollMarginTop | ScrollMarginRight
                | ScrollMarginBottom | ScrollMarginLeft;
            |a: &f32, b: &f32| Some(self.positive(*a, *b)) =>
                FontSize | FontStretch | BorderTopWidth | BorderRightWidth
                | BorderBottomWidth | BorderLeftWidth | FlexGrow | FlexShrink | ColumnRuleWidth
                | OutlineWidth | TextStrokeWidth | Zoom;
            |a: &f32, b: &f32| Some(self.num(*a, *b).clamp(0.0, 1.0)) => Opacity | ShapeImageThreshold;
            // Less than zero is a distance, which does not mix with numbers.
            |a: &f32, b: &f32| match (*a < 0.0, *b < 0.0) {
                (false, false) => Some(self.positive(*a, *b)),
                (true, true) => Some(-self.positive(-*a, -*b)),
                _ => None,
            } => TabSize;
            |a: &Option<f32>, b: &Option<f32>| match (a, b) {
                (Some(a), Some(b)) => Some(Some(self.num(*a, *b))),
                _ => None,
            } => TextDecorationThickness;
            |a: &Option<f32>, b: &Option<f32>| match (a, b) {
                (Some(a), Some(b)) => Some(Some(self.positive(*a, *b))),
                _ => None,
            } => ColumnWidth | Perspective;
            |a: &Option<u32>, b: &Option<u32>| match (a, b) {
                (Some(a), Some(b)) => {
                    let v = self.whole(i64::from(*a), i64::from(*b)).max(1);
                    Some(Some(v as u32))
                }
                _ => None,
            } => ColumnCount;
            |a: &MaxLines, b: &MaxLines| {
                let one = |a: u32, b: u32| self.whole(i64::from(a), i64::from(b)).max(1) as u32;
                match (*a, *b) {
                    (MaxLines::Count(a), MaxLines::Count(b)) => Some(MaxLines::Count(one(a, b))),
                    (MaxLines::CountOrAuto(a), MaxLines::CountOrAuto(b)) => {
                        Some(MaxLines::CountOrAuto(one(a, b)))
                    }
                    _ => None,
                }
            } => LineClamp;
            |a: &u16, b: &u16| {
                Some(self.whole(i64::from(*a), i64::from(*b)).clamp(1, 1000) as u16)
            } => FontWeight;
            |a: &u16, b: &u16| {
                Some(self.whole(i64::from(*a), i64::from(*b)).clamp(1, 65_535) as u16)
            } => Orphans | Widows;
            |a: &i32, b: &i32| Some(self.whole(i64::from(*a), i64::from(*b)) as i32) => Order;
            |a: &crate::values::ZIndex, b: &crate::values::ZIndex| match (a, b) {
                (crate::values::ZIndex::Index(a), crate::values::ZIndex::Index(b)) => {
                    let v = self.whole(i64::from(*a), i64::from(*b));
                    Some(crate::values::ZIndex::Index(v as i32))
                }
                _ => None,
            } => ZIndex;
            |a: &Rgba, b: &Rgba| Some(self.rgba(*a, *b)) => Color;
            |a: &crate::values::Color, b: &crate::values::Color| Some(self.color(*a, *b)) =>
                BorderTopColor | BorderRightColor | BorderBottomColor | BorderLeftColor
                | BackgroundColor | TextEmphasisColor | TextFillColor | TextStrokeColor | TapHighlightColor | TextDecorationColor | ColumnRuleColor | OutlineColor;
            |a: &Option<crate::values::Color>, b: &Option<crate::values::Color>| match (a, b) {
                (Some(a), Some(b)) => Some(Some(self.color(*a, *b))),
                _ => None,
            } => AccentColor | CaretColor;
            |a: &Option<Rc<[crate::values::Color; 2]>>, b: &Option<Rc<[crate::values::Color; 2]>>| {
                match (a, b) {
                    (Some(a), Some(b)) => {
                        Some(Some(Rc::new([0, 1].map(|i| self.color(a[i], b[i])))))
                    }
                    _ => None,
                }
            } => ScrollbarColor;
            |a: &LengthPercentage, b: &LengthPercentage| self.length(a, b) => TextIndent | OffsetDistance;
            |a: &LengthPercentage, b: &LengthPercentage| self.length_up(a, b) =>
                PaddingTop | PaddingRight | PaddingBottom | PaddingLeft | RowGap | ColumnGap | ShapeMargin;
            |a: &LengthOrAuto, b: &LengthOrAuto| self.auto(a, b) =>
                MarginTop | MarginRight | MarginBottom | MarginLeft | Top | Right | Bottom | Left;
            |a: &LengthOrAuto, b: &LengthOrAuto| self.auto_up(a, b) =>
                ScrollPaddingTop | ScrollPaddingRight | ScrollPaddingBottom | ScrollPaddingLeft;
            |a: &Size, b: &Size| self.size(a, b) =>
                Width | Height | MinWidth | MinHeight | MaxWidth | MaxHeight;
            |a: &crate::values::LineHeight, b: &crate::values::LineHeight| {
                use crate::values::LineHeight as L;
                match (a, b) {
                    (L::Number(a), L::Number(b)) => Some(L::Number(self.positive(*a, *b))),
                    (L::Px(a), L::Px(b)) => Some(L::Px(self.positive(*a, *b))),
                    _ => None,
                }
            } => LineHeight;
            |a: &crate::values::VerticalAlign, b: &crate::values::VerticalAlign| {
                use crate::values::VerticalAlign as V;
                let length = |v: &V| match v {
                    V::Length(l) => Some(l.clone()),
                    V::Baseline => Some(LengthPercentage::ZERO),
                    _ => None,
                };
                self.length(&length(a)?, &length(b)?).map(V::Length)
            } => VerticalAlign | BaselineShift;
            |a: &crate::values::BorderSpacing, b: &crate::values::BorderSpacing| {
                Some(crate::values::BorderSpacing {
                    x: self.positive(a.x, b.x),
                    y: self.positive(a.y, b.y),
                })
            } => BorderSpacing;
            |a: &CornerRadius, b: &CornerRadius| self.corner(a, b) =>
                BorderTopLeftRadius | BorderTopRightRadius | BorderBottomRightRadius
                | BorderBottomLeftRadius;
            |a: &Position2D, b: &Position2D| self.position(a, b) =>
                ObjectPosition | PerspectiveOrigin;
            |a: &Pivot, b: &Pivot| {
                Some(Pivot::new(Position3D {
                    x: self.length(&a.x, &b.x)?,
                    y: self.length(&a.y, &b.y)?,
                    z: self.num(a.z, b.z),
                }))
            } => TransformOrigin;
            |a: &List<Position2D>, b: &List<Position2D>| {
                self.repeated(a, b, origin.clone(), |a, b| self.position(a, b))
            } => BackgroundPosition | MaskPosition;
            |a: &List<LengthPercentage>, b: &List<LengthPercentage>| {
                self.repeated(a, b, LengthPercentage::Percent(0.0), |a, b| self.length(a, b))
            } => BackgroundPositionX | BackgroundPositionY | MaskPositionX | MaskPositionY;
            |a: &List<crate::values::BackgroundSize>, b: &List<crate::values::BackgroundSize>| {
                self.repeated(a, b, auto.clone(), |a, b| self.background_size(a, b))
            } => BackgroundSize | MaskSize;
            |a: &List<crate::values::BackgroundImage>, b: &List<crate::values::BackgroundImage>| {
                self.images(a, b)
            } => BackgroundImage | MaskImage;
            |a: &Option<LengthPercentage>, b: &Option<LengthPercentage>| {
                self.length(a.as_ref()?, b.as_ref()?).map(Some)
            } => TextUnderlineOffset;
            |a: &Option<Position2D>, b: &Option<Position2D>| {
                self.position(a.as_ref()?, b.as_ref()?).map(Some)
            } => OffsetAnchor;
            |a: &more::DecorationInset, b: &more::DecorationInset| match (a, b) {
                (more::DecorationInset::By(a, b), more::DecorationInset::By(c, d)) => {
                    Some(more::DecorationInset::By(self.length(a, c)?, self.length(b, d)?))
                }
                _ => None,
            } => TextDecorationInset;
            |a: &more::OffsetPosition, b: &more::OffsetPosition| match (a, b) {
                (more::OffsetPosition::At(a), more::OffsetPosition::At(b)) => {
                    self.position(a, b).map(more::OffsetPosition::At)
                }
                _ => None,
            } => OffsetPosition;
            |a: &more::OffsetRotate, b: &more::OffsetRotate| (a.auto == b.auto).then(|| more::OffsetRotate {
                auto: a.auto,
                angle: self.num(a.angle, b.angle),
            }) => OffsetRotate;
            |a: &Option<Rc<OffsetPath>>, b: &Option<Rc<OffsetPath>>| {
                self.way(a.as_ref()?, b.as_ref()?).map(|w| Some(Rc::new(w)))
            } => OffsetPath;
            |a: &Option<Rc<FloatShape>>, b: &Option<Rc<FloatShape>>| {
                match (&**a.as_ref()?, &**b.as_ref()?) {
                    (FloatShape::Shape(a, x), FloatShape::Shape(b, y)) if x == y => {
                        self.shape(a, b).map(|s| Some(Rc::new(FloatShape::Shape(s, *x))))
                    }
                    _ => None,
                }
            } => ShapeOutside;
            |a: &ImageSides, b: &ImageSides| self.image_sides(a, b) =>
                BorderImageWidth | BorderImageOutset | MaskBorderWidth | MaskBorderOutset;
            |a: &ImageSlice, b: &ImageSlice| {
                let sides = self.image_sides(&a.sides, &b.sides).filter(|_| a.fill == b.fill);
                sides.map(|sides| ImageSlice { sides, fill: a.fill })
            } => BorderImageSlice | MaskBorderSlice;
            |a: &more::TextSizeAdjust, b: &more::TextSizeAdjust| match (a, b) {
                (more::TextSizeAdjust::Factor(a), more::TextSizeAdjust::Factor(b)) => {
                    Some(more::TextSizeAdjust::Factor(self.positive(*a, *b)))
                }
                _ => None,
            } => TextSizeAdjust;
            |a: &Option<more::FontSizeAdjust>, b: &Option<more::FontSizeAdjust>| {
                let (a, b) = (a.as_ref()?, b.as_ref()?);
                (a.metric == b.metric).then_some(())?;
                Some(Some(more::FontSizeAdjust {
                    metric: a.metric,
                    value: Some(self.positive(a.value?, b.value?)),
                }))
            } => FontSizeAdjust;
            |a: &List<FontSetting>, b: &List<FontSetting>| {
                let same = a.len() == b.len() && !a.is_empty();
                let one = |(a, b): (&FontSetting, &FontSetting)| {
                    let value = self.num(a.value, b.value);
                    (a.tag == b.tag).then_some(FontSetting { tag: a.tag, value })
                };
                let all = a.iter().zip(b.iter()).map(one);
                same.then(|| all.collect::<Option<Vec<_>>>())?.map(Into::into)
            } => FontVariationSettings;
            |a: &HyphenLimits, b: &HyphenLimits| {
                let one = |i: usize| match (a.0[i], b.0[i]) {
                    (Some(a), Some(b)) => {
                        let v = self.whole(a.into(), b.into());
                        Some(Some(v.clamp(0, 65_535) as u16))
                    }
                    (None, None) => Some(None),
                    _ => None,
                };
                Some(HyphenLimits([one(0)?, one(1)?, one(2)?]))
            } => HyphenateLimitChars;
            |a: &List<Shadow>, b: &List<Shadow>| self.shadows(a, b) => BoxShadow | TextShadow;
            |a: &List<FilterFunction>, b: &List<FilterFunction>| self.filters(a, b) =>
                Filter | BackdropFilter;
            |a: &Transforms, b: &Transforms| transforms(self, a, b) => Transform;
            |a: &Transforms, b: &Transforms| crate::space::single(self, a, b) =>
                Translate | Rotate | Scale;
            |a: &List<GridTrack>, b: &List<GridTrack>| self.tracks(a, b) =>
                GridTemplateColumns | GridTemplateRows;
            |a: &List<TrackSize>, b: &List<TrackSize>| {
                if a.len() != b.len() || a.is_empty() {
                    return None;
                }
                let all = a.iter().zip(b.iter()).map(|(a, b)| self.track(a, b));
                all.collect::<Option<Vec<_>>>().map(Into::into)
            } => GridAutoColumns | GridAutoRows;
            |a: &FlexBasis, b: &FlexBasis| self.flex_basis(a, b) => FlexBasis;
            |a: &crate::values::FitTolerance, b: &crate::values::FitTolerance| {
                use crate::values::FitTolerance as F;
                match (a, b) {
                    (F::Length(a), F::Length(b)) => self.length_up(a, b).map(F::Length),
                    _ => None,
                }
            } => FitTolerance;
            |a: &IntrinsicLength, b: &IntrinsicLength| match (a.px(), b.px()) {
                (Some(x), Some(y)) if a.is_auto() == b.is_auto() => {
                    Some(IntrinsicLength::new(a.is_auto(), Some(self.positive(x, y))))
                }
                _ => None,
            } => ContainIntrinsicWidth | ContainIntrinsicHeight;
            |a: &crate::values::AspectRatio, b: &crate::values::AspectRatio| {
                let (x, y) = (a.ratio?, b.ratio?);
                if a.auto != b.auto || x <= 0.0 || y <= 0.0 {
                    return None;
                }
                // Ratios cannot be added. CSS Values 4 now has the second
                // value then, but the tests of `aspect-ratio` keep the one
                // below, as an older text had it.
                if !self.is_mix() {
                    return Some(*a);
                }
                let ratio = finite(self.num(x.ln(), y.ln()).exp());
                (ratio > 0.0).then_some(crate::values::AspectRatio {
                    auto: a.auto,
                    ratio: Some(ratio),
                })
            } => AspectRatio;
            |a: &Option<Rc<ClipRect>>, b: &Option<Rc<ClipRect>>| {
                let (a, b) = (a.as_ref()?, b.as_ref()?);
                let one = |a: &LengthOrAuto, b: &LengthOrAuto| match (a, b) {
                    (LengthOrAuto::Auto, LengthOrAuto::Auto) => Some(LengthOrAuto::Auto),
                    _ => self.auto(a, b),
                };
                Some(Some(Rc::new(ClipRect {
                    top: one(&a.top, &b.top)?,
                    right: one(&a.right, &b.right)?,
                    bottom: one(&a.bottom, &b.bottom)?,
                    left: one(&a.left, &b.left)?,
                })))
            } => Clip;
            |a: &Option<Rc<crate::values::ClipPath>>, b: &Option<Rc<crate::values::ClipPath>>| {
                self.shape(a.as_ref()?, b.as_ref()?).map(|s| Some(Rc::new(s)))
            } => ClipPath;
            |a: &crate::values::Visibility, b: &crate::values::Visibility| {
                use crate::values::Visibility as V;
                match self.op {
                    Op::Mix(t) if *a == V::Visible || *b == V::Visible => {
                        Some(between(*a, *b, t, V::Visible))
                    }
                    _ => None,
                }
            } => Visibility;
        }
    }
}

/// `a` at 0 and `b` at 1, and something else between.
fn between<T>(a: T, b: T, t: f64, inside: T) -> T {
    match t {
        t if t <= 0.0 => a,
        t if t >= 1.0 => b,
        _ => inside,
    }
}

/// The value at `t` of one that cannot be interpolated.
pub(crate) fn flip(a: &Value, b: &Value, t: f64) -> Value {
    // What is shown at one end is shown all the way.
    match (a, b) {
        (Value::Display(Display::None), Value::Display(d))
        | (Value::Display(d), Value::Display(Display::None)) => {
            let (Value::Display(a), Value::Display(b)) = (a, b) else {
                return b.clone();
            };
            Value::Display(between(*a, *b, t, *d))
        }
        (Value::ContentVisibility(ContentVisibility::Hidden), Value::ContentVisibility(v))
        | (Value::ContentVisibility(v), Value::ContentVisibility(ContentVisibility::Hidden)) => {
            let (Value::ContentVisibility(a), Value::ContentVisibility(b)) = (a, b) else {
                return b.clone();
            };
            Value::ContentVisibility(between(*a, *b, t, *v))
        }
        (Value::Overlay(a), Value::Overlay(b)) => Value::Overlay(between(*a, *b, t, true)),
        _ if t < 0.5 => a.clone(),
        _ => b.clone(),
    }
}

/// Whether the value right at a keyframe may look different from the one in the
/// keyframe, since lists are filled up to the length of the other one.
pub(crate) fn is_padded(id: P) -> bool {
    matches!(
        id,
        P::Transform
            | P::Translate
            | P::Rotate
            | P::Scale
            | P::Filter
            | P::BackdropFilter
            | P::BoxShadow
            | P::TextShadow
            | P::BackgroundPosition
            | P::BackgroundPositionX
            | P::BackgroundPositionY
            | P::MaskPositionX
            | P::MaskPositionY
            | P::BackgroundSize
            | P::MaskPosition
            | P::MaskSize
            | P::VerticalAlign
            | P::BaselineShift
    )
}

/// Whether animations and transitions leave a property alone.
pub(crate) fn is_fixed(id: P) -> bool {
    match id {
        P::RowGapNormal | P::ColumnGapNormal | P::Overlay => false,
        P::Direction
        | P::WritingMode
        | P::UnicodeBidi
        | P::TextOrientation
        | P::TextCombineUpright
        | P::ContainerType
        | P::ContainerName
        | P::WillChange
        | P::AnimationName
        | P::AnimationDuration
        | P::AnimationTimingFunction
        | P::AnimationIterationCount
        | P::AnimationDirection
        | P::AnimationPlayState
        | P::AnimationDelay
        | P::AnimationFillMode
        | P::AnimationComposition
        | P::AnimationTimeline
        | P::AnimationRangeStart
        | P::AnimationRangeEnd
        | P::ScrollTimelineName
        | P::ScrollTimelineAxis
        | P::ViewTimelineName
        | P::ViewTimelineAxis
        | P::ViewTimelineInset
        | P::TimelineScope
        | P::TransitionProperty
        | P::TransitionDuration
        | P::TransitionTimingFunction
        | P::TransitionDelay
        | P::TransitionBehavior
        | P::InterpolateSize => true,
        id => id.name().starts_with("-lean-"),
    }
}

fn join<T: Clone>(a: &List<T>, b: &List<T>) -> List<T> {
    match (a.is_empty(), b.is_empty()) {
        (true, _) => b.clone(),
        (_, true) => a.clone(),
        _ => a.iter().chain(b.iter()).cloned().collect::<Vec<T>>().into(),
    }
}

fn all<T, const N: usize>(v: [Option<T>; N]) -> Option<[T; N]> {
    let v: Vec<T> = v.into_iter().collect::<Option<_>>()?;
    v.try_into().ok()
}

/// A size as the basis of a `calc-size()`, if it can be one.
fn basis_of(s: &Size) -> Option<SizeBasis> {
    let fits = *s != Size::None && s.within().is_none();
    fits.then(|| SizeBasis::Size(s.clone()))
}

pub(crate) fn count(n: &CalcNode) -> usize {
    match n {
        CalcNode::Linear { .. } => 1,
        CalcNode::Sum(v) | CalcNode::Min(v) | CalcNode::Max(v) => {
            1 + v.iter().map(count).sum::<usize>()
        }
        CalcNode::Scale(_, n) => 1 + count(n),
        CalcNode::Within(_, l) => 1 + terms(l),
        CalcNode::Basis => 1,
        CalcNode::Anchor(f) => 1 + f.fallback.as_ref().map_or(0, terms),
        // Only those within another size, which are not put together.
        CalcNode::Sized(_) => MAX_TERMS,
        CalcNode::Math(m) => 1 + m.parts().into_iter().map(count).sum::<usize>(),
    }
}

fn terms(l: &LengthPercentage) -> usize {
    match l {
        LengthPercentage::Calc(n) => count(n),
        _ => 1,
    }
}

/// Path data with absolute coordinates, as scripts see it.
pub(crate) fn absolute_path(text: &str) -> Option<String> {
    let one = |(c, v): (char, Vec<f32>)| {
        let v = v.iter().map(|v| crate::serialize::with_unit(*v, ""));
        std::iter::once(c.to_string())
            .chain(v)
            .collect::<Vec<_>>()
            .join(" ")
    };
    let all = path_steps(text)?.into_iter().map(one);
    Some(all.collect::<Vec<_>>().join(" "))
}

/// The commands of path data in absolute coordinates, with a letter each. The
/// text was checked when it was parsed.
fn path_steps(text: &str) -> Option<Vec<(char, Vec<f32>)>> {
    let mut out: Vec<(char, Vec<f32>)> = Vec::new();
    let b = text.as_bytes();
    let mut i = 0;
    let mut command = ' ';
    // Where the pen is, and where the open part began.
    let (mut at, mut start) = ((0.0f32, 0.0f32), (0.0f32, 0.0f32));
    let blank = |c: u8| c.is_ascii_whitespace() || c == b',';
    loop {
        while i < b.len() && blank(b[i]) {
            i += 1;
        }
        let Some(&c) = b.get(i) else { break };
        if c.is_ascii_alphabetic() {
            command = c as char;
            i += 1;
        } else if command.eq_ignore_ascii_case(&'z') {
            return None;
        }
        let n = match command.to_ascii_uppercase() {
            'M' | 'L' | 'T' => 2,
            'H' | 'V' => 1,
            'C' => 6,
            'S' | 'Q' => 4,
            'A' => 7,
            'Z' => 0,
            _ => return None,
        };
        let mut v = Vec::with_capacity(n);
        for k in 0..n {
            while i < b.len() && blank(b[i]) {
                i += 1;
            }
            let from = i;
            if command.eq_ignore_ascii_case(&'a') && (k == 3 || k == 4) {
                i += 1;
            } else {
                if matches!(b.get(i), Some(b'+' | b'-')) {
                    i += 1;
                }
                let mut dot = false;
                while let Some(c) = b.get(i) {
                    match c {
                        b'0'..=b'9' => {}
                        b'.' if !dot => dot = true,
                        _ => break,
                    }
                    i += 1;
                }
                if matches!(b.get(i), Some(b'e' | b'E')) {
                    i += 1;
                    if matches!(b.get(i), Some(b'+' | b'-')) {
                        i += 1;
                    }
                    while matches!(b.get(i), Some(b'0'..=b'9')) {
                        i += 1;
                    }
                }
            }
            v.push(finite(text.get(from..i)?.parse().ok()?));
        }
        let upper = command.to_ascii_uppercase();
        if command.is_ascii_lowercase() {
            match upper {
                'H' => v[0] += at.0,
                'V' => v[0] += at.1,
                'A' => {
                    v[5] += at.0;
                    v[6] += at.1;
                }
                _ => {
                    for p in v.chunks_exact_mut(2) {
                        p[0] += at.0;
                        p[1] += at.1;
                    }
                }
            }
        }
        match upper {
            'H' => at.0 = v[0],
            'V' => at.1 = v[0],
            'Z' => at = start,
            _ => at = (v[n - 2], v[n - 1]),
        }
        if upper == 'M' {
            start = at;
        }
        out.push((upper, v));
        // More pairs after a move are lines.
        command = match command {
            'M' => 'L',
            'm' => 'l',
            c => c,
        };
    }
    Some(out)
}

// ----- transforms -----

/// The function that does nothing in the place of another.
pub(crate) fn identity(like: &TransformOp) -> TransformOp {
    let zero = LengthPercentage::ZERO;
    match like {
        TransformOp::Matrix(_) => TransformOp::Matrix([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]),
        TransformOp::Translate(..) => TransformOp::Translate(zero.clone(), zero),
        TransformOp::Scale(..) => TransformOp::Scale(1.0, 1.0),
        TransformOp::Rotate(_) => TransformOp::Rotate(0.0),
        TransformOp::Skew(..) => TransformOp::Skew(0.0, 0.0),
    }
}

/// Two functions of the same kind.
pub(crate) fn step(by: Blend, a: &TransformOp, b: &TransformOp) -> Option<TransformOp> {
    use TransformOp::*;
    Some(match (a, b) {
        (Translate(x, y), Translate(u, v)) => Translate(by.length(x, u)?, by.length(y, v)?),
        (Scale(x, y), Scale(u, v)) => Scale(by.factor(*x, *u), by.factor(*y, *v)),
        (Rotate(a), Rotate(b)) => Rotate(by.num(*a, *b)),
        // `skewX()` and `skewY()` are different functions.
        (Skew(x, y), Skew(u, v)) if x * v == 0.0 && y * u == 0.0 || x * y != 0.0 => {
            Skew(by.num(*x, *u), by.num(*y, *v))
        }
        (Matrix(a), Matrix(b)) => Matrix(Parts::blend(by, a, b)?),
        _ => return None,
    })
}

/// Lists of functions (CSS Transforms 1, 12).
fn transforms(by: Blend, a: &Transforms, b: &Transforms) -> Option<Transforms> {
    if !(a.space().is_empty() && b.space().is_empty()) {
        return crate::space::lists(by, a, b);
    }
    if by.op == Op::Add {
        return Some([&**a, &**b].concat().into());
    }
    let n = a.len().max(b.len());
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let one = match (a.get(i), b.get(i)) {
            (Some(a), Some(b)) => step(by, a, b),
            (Some(a), None) => step(by, a, &identity(a)),
            (None, Some(b)) => step(by, &identity(b), b),
            (None, None) => None,
        };
        match one {
            Some(op) => out.push(op),
            None => {
                // From here on it is about what the rest does as a whole.
                let rest = |l: &[TransformOp]| Whole::of(l.get(i..).unwrap_or(&[]));
                let (a, b) = (rest(a)?, rest(b)?);
                let matrix = Parts::blend(by, &a.matrix, &b.matrix)?;
                let zero = LengthPercentage::ZERO;
                let x = by.length(&a.x, &b.x)?;
                let y = by.length(&a.y, &b.y)?;
                if x != zero || y != zero {
                    out.push(TransformOp::Translate(x, y));
                }
                out.push(TransformOp::Matrix(matrix));
                break;
            }
        }
    }
    Some(out.into())
}

/// What some functions do together: a matrix without a translation, and that.
pub(crate) struct Whole {
    pub matrix: [f32; 6],
    pub x: LengthPercentage,
    pub y: LengthPercentage,
}

impl Whole {
    /// `None` if a percentage of the width moves things up or down, or the
    /// other way round: there is no function for that.
    pub fn of(list: &[TransformOp]) -> Option<Whole> {
        let mut m = [1.0f64, 0.0, 0.0, 1.0];
        let (mut px, mut py) = ((0.0f64, 0.0f64), (0.0f64, 0.0f64));
        let mut turn = |n: [f64; 4]| {
            m = [
                m[0] * n[0] + m[2] * n[1],
                m[1] * n[0] + m[3] * n[1],
                m[0] * n[2] + m[2] * n[3],
                m[1] * n[2] + m[3] * n[3],
            ];
            m
        };
        for op in list {
            let now = turn([1.0, 0.0, 0.0, 1.0]);
            let mut shift = |x: f64, y: f64| {
                px.0 += now[0] * x + now[2] * y;
                py.0 += now[1] * x + now[3] * y;
            };
            match op {
                TransformOp::Matrix(v) => {
                    let v = v.map(f64::from);
                    shift(v[4], v[5]);
                    turn([v[0], v[1], v[2], v[3]]);
                }
                TransformOp::Translate(x, y) => {
                    let (x, y) = (crate::space::split(x)?, crate::space::split(y)?);
                    shift(x.0, y.0);
                    let small = |v: f64| v.abs() < 1e-6;
                    if !small(now[1] * x.1) || !small(now[2] * y.1) {
                        return None;
                    }
                    px.1 += now[0] * x.1;
                    py.1 += now[3] * y.1;
                }
                TransformOp::Scale(x, y) => {
                    turn([f64::from(*x), 0.0, 0.0, f64::from(*y)]);
                }
                TransformOp::Rotate(a) => {
                    let (sin, cos) = f64::from(*a).to_radians().sin_cos();
                    turn([cos, sin, -sin, cos]);
                }
                TransformOp::Skew(x, y) => {
                    let tan = |v: f32| f64::from(v).to_radians().tan();
                    turn([1.0, tan(*y), tan(*x), 1.0]);
                }
            }
        }
        let m = turn([1.0, 0.0, 0.0, 1.0]).map(|v| finite(v as f32));
        let length = |(px, percent): (f64, f64)| {
            let (px, percent) = (finite(px as f32), finite(percent as f32));
            to_lp(CalcNode::Linear { px, percent })
        };
        Some(Whole {
            matrix: [m[0], m[1], m[2], m[3], 0.0, 0.0],
            x: length(px),
            y: length(py),
        })
    }
}

/// A matrix as a translation, a rotation, a skew along x and a scaling.
pub(crate) struct Parts {
    pub translate: (f64, f64),
    /// In degrees.
    pub rotate: f64,
    pub skew: f64,
    pub scale: (f64, f64),
}

impl Parts {
    /// `None` if it squeezes everything into a line.
    pub fn of(m: &[f32; 6]) -> Option<Parts> {
        let [a, b, c, d, e, f] = m.map(f64::from);
        let det = a * d - b * c;
        if det.abs() < 1e-12 || !det.is_finite() {
            return None;
        }
        let x = a.hypot(b);
        let mut own = Parts {
            translate: (e, f),
            rotate: b.atan2(a).to_degrees(),
            skew: (a * c + b * d) / det,
            scale: (x, det / x),
        };
        // Of the two ways to mirror, the one that needs less of a turn.
        if det < 0.0 && a < d {
            own.scale = (-x, -det / x);
            own.rotate += if own.rotate > 0.0 { -180.0 } else { 180.0 };
            own.skew = -own.skew;
            // `skew` is about the scaled y, whose sign has changed as well.
            own.skew = (a * c + b * d) / (own.scale.0 * own.scale.1);
        }
        Some(own)
    }

    /// Turns so that it is not the long way around to another one.
    pub fn near(&mut self, to: &Parts) {
        if (self.rotate - to.rotate).abs() > 180.0 {
            self.rotate += if self.rotate < to.rotate {
                360.0
            } else {
                -360.0
            };
        }
    }

    fn matrix(&self) -> [f32; 6] {
        let (sin, cos) = self.rotate.to_radians().sin_cos();
        let ((x, y), k) = (self.scale, self.skew);
        let (u, v) = (k * y, y);
        [
            x * cos,
            x * sin,
            u * cos - v * sin,
            u * sin + v * cos,
            self.translate.0,
            self.translate.1,
        ]
        .map(|v| finite(v as f32))
    }

    fn blend(by: Blend, a: &[f32; 6], b: &[f32; 6]) -> Option<[f32; 6]> {
        let same = a == b && by.is_mix();
        let (mut a, b, own) = (Parts::of(a)?, Parts::of(b)?, *a);
        if same {
            return Some(own);
        }
        let (num, one): (fn(f64, f64, f64) -> f64, f64) = match by.op {
            Op::Mix(t) => {
                a.near(&b);
                (|a, b, t| a + (b - a) * t, t)
            }
            _ => (|a, b, _| a + b, 0.0),
        };
        let less = if by.is_mix() { 0.0 } else { 1.0 };
        let own = Parts {
            translate: (
                num(a.translate.0, b.translate.0, one),
                num(a.translate.1, b.translate.1, one),
            ),
            rotate: num(a.rotate, b.rotate, one),
            skew: num(a.skew, b.skew, one),
            scale: (
                num(a.scale.0, b.scale.0, one) - less,
                num(a.scale.1, b.scale.1, one) - less,
            ),
        };
        Some(own.matrix())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn by(op: Op) -> Blend {
        Blend {
            op,
            current: Rgba::BLACK,
            oklab: false,
            keywords: false,
        }
    }

    #[test]
    fn matrices_come_apart_and_together() {
        for m in [
            [1.0, 0.0, 0.0, 1.0, 5.0, 6.0],
            [0.0, 7.0, -1.0, 0.0, 6.0, 0.0],
            [7.0, 0.0, 1.0, 1.0, 0.0, 0.0],
            [-1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            [1.0, 0.5, 0.2, -3.0, 0.0, 0.0],
        ] {
            let back = Parts::of(&m).unwrap().matrix();
            let near = m.iter().zip(back).all(|(a, b)| (a - b).abs() < 1e-4);
            assert!(near, "{m:?} {back:?}");
        }
        assert!(Parts::of(&[0.0; 6]).is_none());
        assert!(Parts::of(&[f32::MAX; 6]).is_none());
    }

    #[test]
    fn odd_numbers_stay_finite() {
        for t in [f64::NAN, f64::INFINITY, -1e300, 1e300] {
            let b = by(Op::Mix(t));
            assert!(b.num(1.0, 2.0).is_finite());
            b.whole(1, i64::from(i32::MAX));
            b.rgba(Rgba::BLACK, Rgba::rgb(1, 2, 3));
            let l = b.length(&LengthPercentage::Px(3.0), &LengthPercentage::Percent(1.0));
            assert!(l.unwrap().resolve(10.0).is_finite());
        }
    }

    #[test]
    fn paths_become_absolute() {
        let steps = path_steps("m10 10h5v-5l1,1 2-2z").unwrap();
        let last = steps.iter().rev().nth(1).unwrap();
        assert_eq!(*last, ('L', vec![18.0, 4.0]));
        assert!(path_steps("M0 0 z 4").is_none());
    }
}
