//! Computed values as text, for `getComputedStyle`.

use std::fmt::Write;

use crate::motion::Time;
use crate::properties::{ComputedStyle, PropertyId, Value};
use crate::short_text::sides as four;
use crate::shorthands::{Flow, Property};
use crate::space::{plain_text, Transforms};
use crate::values::*;

pub(crate) fn number(v: f32) -> String {
    let v = (f64::from(v) * 1e4).round() / 1e4;
    // No minus in front of a zero.
    (v + 0.0).to_string()
}

pub(crate) fn ident(name: &str) -> String {
    let mut out = String::new();
    // Writing to a string does not fail.
    let _ = cssparser::serialize_identifier(name, &mut out);
    out
}

pub(crate) fn all<T>(list: &[T], sep: &str, f: impl Fn(&T) -> String) -> String {
    list.iter().map(f).collect::<Vec<_>>().join(sep)
}

/// `animation-range-start` or `-end`; a name alone stands for the place `whole`.
fn range_edges(list: &[crate::motion::RangeEdge], whole: f32) -> String {
    use crate::motion::RangeEdge as E;
    match list {
        [] => "normal".into(),
        v => all(v, ", ", |e| match e {
            E::Normal => "normal".into(),
            E::At(None, at) => length(at),
            E::At(Some(n), at) if *at == LengthPercentage::Percent(whole) => n.as_str().into(),
            E::At(Some(n), at) => format!("{} {}", n.as_str(), length(at)),
        }),
    }
}

fn calc(node: &CalcNode) -> String {
    match node {
        CalcNode::Linear { px, percent: 0.0 } => format!("{}px", number(*px)),
        CalcNode::Linear { px: 0.0, percent } => format!("{}%", number(percent * 100.0)),
        CalcNode::Linear { px, percent } => {
            let sign = if *px < 0.0 { '-' } else { '+' };
            format!("{}% {sign} {}px", number(percent * 100.0), number(px.abs()))
        }
        // A single value or `size` needs no parentheses in a sum.
        CalcNode::Sum(v) => all(v, " + ", |n| match n {
            CalcNode::Basis => calc(n),
            CalcNode::Linear { px, percent } if *px == 0.0 || *percent == 0.0 => calc(n),
            n => format!("({})", calc(n)),
        }),
        CalcNode::Basis => "size".into(),
        CalcNode::Sized(c) => {
            use crate::values::{Size, SizeBasis};
            let (basis, value) = c.parts();
            let basis = match basis {
                SizeBasis::Any => "any".into(),
                SizeBasis::Content => "content".into(),
                SizeBasis::Size(Size::Length(l)) => length(l),
                SizeBasis::Size(s) => size(s),
            };
            format!("calc-size({basis}, {})", calc(value))
        }
        CalcNode::Scale(f, n) if **n == CalcNode::Basis => format!("{} * size", number(*f)),
        CalcNode::Scale(f, n) => format!("{} * ({})", number(*f), calc(n)),
        CalcNode::Min(v) => format!("min({})", all(v, ", ", calc)),
        CalcNode::Max(v) => format!("max({})", all(v, ", ", calc)),
        CalcNode::Within(Within::FitContent, l) => format!("fit-content({})", length(l)),
        CalcNode::Within(Within::Stretch, l) => format!("stretch({})", length(l)),
        CalcNode::Math(m) => m.text(&calc),
        CalcNode::Anchor(f) => f.to_css(),
    }
}

pub(crate) fn length(l: &LengthPercentage) -> String {
    match l {
        LengthPercentage::Px(v) => format!("{}px", number(*v)),
        LengthPercentage::Percent(f) => format!("{}%", number(f * 100.0)),
        LengthPercentage::Calc(n) => match &**n {
            n @ (CalcNode::Min(_)
            | CalcNode::Max(_)
            | CalcNode::Within(..)
            | CalcNode::Sized(_)
            | CalcNode::Anchor(_)) => calc(n),
            n @ CalcNode::Math(m) if m.is_function() => calc(n),
            // A percentage of nothing is only kept between two values.
            CalcNode::Linear { px, percent: 0.0 } => {
                let sign = if *px < 0.0 { '-' } else { '+' };
                format!("calc(0% {sign} {}px)", number(px.abs()))
            }
            n => format!("calc({})", calc(n)),
        },
    }
}

fn size(s: &Size) -> String {
    match s {
        Size::Auto => "auto".into(),
        Size::None => "none".into(),
        Size::MinContent => "min-content".into(),
        Size::MaxContent => "max-content".into(),
        Size::Length(l) => length(l),
        Size::FitContent => "fit-content".into(),
        Size::Stretch => "stretch".into(),
    }
}

fn breadth(b: &TrackBreadth) -> String {
    match b {
        TrackBreadth::Length(l) => length(l),
        TrackBreadth::Fr(f) => format!("{}fr", number(*f)),
        TrackBreadth::Auto => "auto".into(),
        TrackBreadth::MinContent => "min-content".into(),
        TrackBreadth::MaxContent => "max-content".into(),
    }
}

fn track_size(t: &TrackSize) -> String {
    match t {
        TrackSize::Breadth(b) => breadth(b),
        TrackSize::MinMax(a, b) => format!("minmax({}, {})", breadth(a), breadth(b)),
        TrackSize::FitContent(l) => format!("fit-content({})", length(l)),
    }
}

fn track(t: &GridTrack) -> String {
    match t {
        GridTrack::Size(t) => track_size(t),
        GridTrack::Subgrid => "subgrid".into(),
        GridTrack::LineNames(names) => format!("[{}]", all(names, " ", |n| ident(n))),
        GridTrack::Repeat(count, inner) => {
            let count = match count {
                GridRepeat::Count(n) => n.to_string(),
                GridRepeat::AutoFill => "auto-fill".into(),
                GridRepeat::AutoFit => "auto-fit".into(),
            };
            format!("repeat({count}, {})", all(inner, " ", track))
        }
    }
}

fn template(list: &[GridTrack]) -> String {
    match list {
        [] => "none".into(),
        list => all(list, " ", track),
    }
}

fn auto_tracks(list: &[TrackSize]) -> String {
    match list {
        [] => "auto".into(),
        list => all(list, " ", track_size),
    }
}

fn areas(a: &GridAreas) -> String {
    let mut out = String::new();
    for row in 1..=a.rows {
        out.push_str(if row > 1 { " \"" } else { "\"" });
        for column in 1..=a.columns {
            let area = a.areas.iter().find(|a| {
                (a.row_start..a.row_end).contains(&row)
                    && (a.column_start..a.column_end).contains(&column)
            });
            if column > 1 {
                out.push(' ');
            }
            out.push_str(area.map_or(".", |a| &a.name));
        }
        out.push('"');
    }
    out
}

fn line(l: &GridLine) -> String {
    match l {
        GridLine::Auto => "auto".into(),
        GridLine::Line(n) => n.to_string(),
        GridLine::Span(n) => format!("span {n}"),
        GridLine::Named(name, 0) => ident(name),
        GridLine::Named(name, n) => format!("{n} {}", ident(name)),
        GridLine::SpanNamed(name, 0 | 1) => format!("span {}", ident(name)),
        GridLine::SpanNamed(name, n) => format!("span {n} {}", ident(name)),
    }
}

/// What a line is that is left out of a shorthand after `before`.
fn left_out(before: &GridLine) -> GridLine {
    match before {
        GridLine::Named(name, 0) => GridLine::Named(name.clone(), 0),
        _ => GridLine::Auto,
    }
}

/// Lines with `/` in between, without those that need not be there. Each one
/// left out is like the one at the given position.
fn lines(all: &[&GridLine], like: &[usize]) -> String {
    let mut n = all.len();
    while n > 1 && *all[n - 1] == left_out(all[like[n - 1]]) {
        n -= 1;
    }
    let mut out = line(all[0]);
    for l in &all[1..n] {
        let _ = write!(out, " / {}", line(l));
    }
    out
}

/// The computed value of a grid property, also of the shorthands `grid-row`,
/// `grid-column` and `grid-area`. `None` for other properties.
///
/// For an element with a grid box, scripts see the used tracks as
/// `grid-template-columns` and `grid-template-rows` instead: ask the layout
/// first (`LayoutResult::grid_template`).
pub fn grid_value(style: &ComputedStyle, property: &str) -> Option<String> {
    let r = &*style.rare;
    let (top, bottom) = (&r.grid_row_start, &r.grid_row_end);
    let (left, right) = (&r.grid_column_start, &r.grid_column_end);
    Some(match property {
        "grid-template-columns" => template(&r.grid_template_columns),
        "grid-template-rows" => template(&r.grid_template_rows),
        "grid-template-areas" => match &r.grid_template_areas {
            Some(a) => areas(a),
            None => "none".into(),
        },
        "grid-auto-columns" => auto_tracks(&r.grid_auto_columns),
        "grid-auto-rows" => auto_tracks(&r.grid_auto_rows),
        "grid-auto-flow" => match (r.grid_auto_flow.column, r.grid_auto_flow.dense) {
            (false, false) => "row",
            (false, true) => "dense",
            (true, false) => "column",
            (true, true) => "column dense",
        }
        .into(),
        "grid-lanes-direction" => {
            let d = r.grid_lanes_direction;
            let mut out = String::from(match d.rows {
                None => "normal",
                Some(true) => "row",
                Some(false) => "column",
            });
            for (yes, word) in [
                (d.fill_reverse, " fill-reverse"),
                (d.track_reverse, " track-reverse"),
            ] {
                out += if yes { word } else { "" };
            }
            out
        }
        "grid-lanes-pack" => r.grid_lanes_pack.as_str().into(),
        "fit-tolerance" => match &r.fit_tolerance {
            FitTolerance::Normal => "normal".into(),
            FitTolerance::Infinite => "infinite".into(),
            FitTolerance::Length(v) => length(v),
        },
        "grid-row-start" => line(top),
        "grid-row-end" => line(bottom),
        "grid-column-start" => line(left),
        "grid-column-end" => line(right),
        "grid-row" => lines(&[top, bottom], &[0, 0]),
        "grid-column" => lines(&[left, right], &[0, 0]),
        "grid-area" => lines(&[top, left, bottom, right], &[0, 0, 0, 1]),
        _ => return None,
    })
}

fn px(v: f32) -> String {
    format!("{}px", number(v))
}

fn rgba(c: Rgba) -> String {
    if c.a == 255 {
        return format!("rgb({}, {}, {})", c.r, c.g, c.b);
    }
    // Two digits if they are enough to get the same byte again.
    let exact = f64::from(c.a) / 255.0;
    let mut alpha = (exact * 100.0).round() / 100.0;
    if (alpha * 255.0).round() != f64::from(c.a) {
        alpha = (exact * 1000.0).round() / 1000.0;
    }
    format!("rgba({}, {}, {}, {alpha})", c.r, c.g, c.b)
}

fn or_auto(l: &LengthOrAuto) -> String {
    match l {
        LengthOrAuto::Auto => "auto".into(),
        LengthOrAuto::Length(l) => length(l),
    }
}

pub(crate) fn position(p: &Position2D) -> String {
    format!("{} {}", length(&p.x), length(&p.y))
}

/// Values of which the second is left out if it is like the first.
fn pair(a: String, b: String) -> String {
    match a == b {
        true => a,
        false => format!("{a} {b}"),
    }
}

/// The value of `translate`, `rotate` or `scale`.
fn alone(v: &Transforms, flat: impl Fn(&TransformOp) -> String) -> String {
    match (v.space(), &**v) {
        ([op, ..], _) => plain_text(op),
        (_, [op, ..]) => flat(op),
        _ => "none".into(),
    }
}

/// One transform function.
pub(crate) fn transform(op: &TransformOp) -> String {
    let zero = |l: &LengthPercentage| *l == LengthPercentage::ZERO;
    match op {
        TransformOp::Matrix(m) => format!("matrix({})", m.map(number).join(", ")),
        TransformOp::Translate(x, y) if zero(y) => format!("translate({})", length(x)),
        TransformOp::Translate(x, y) => format!("translate({}, {})", length(x), length(y)),
        TransformOp::Scale(x, y) if x == y => format!("scale({})", number(*x)),
        TransformOp::Scale(x, y) => format!("scale({}, {})", number(*x), number(*y)),
        TransformOp::Rotate(a) => format!("rotate({}deg)", number(*a)),
        TransformOp::Skew(x, y) => format!("skew({}deg, {}deg)", number(*x), number(*y)),
    }
}

fn filter(f: &FilterFunction, current: Rgba) -> String {
    use FilterFunction::*;
    let (name, v) = match f {
        Blur(v) => return format!("blur({})", px(*v)),
        HueRotate(v) => return format!("hue-rotate({}deg)", number(*v)),
        DropShadow { x, y, blur, color } => {
            let color = rgba(color.resolve(current));
            return format!("drop-shadow({color} {} {} {})", px(*x), px(*y), px(*blur));
        }
        Url => return "none".into(),
        Brightness(v) => ("brightness", v),
        Contrast(v) => ("contrast", v),
        Grayscale(v) => ("grayscale", v),
        Invert(v) => ("invert", v),
        Opacity(v) => ("opacity", v),
        Saturate(v) => ("saturate", v),
        Sepia(v) => ("sepia", v),
    };
    format!("{name}({})", number(*v))
}

fn shadow(s: &Shadow, current: Rgba, is_box: bool) -> String {
    let mut out = rgba(s.color.resolve(current));
    for v in [s.x, s.y, s.blur] {
        out = format!("{out} {}", px(v));
    }
    if is_box {
        out = format!("{out} {}", px(s.spread));
    }
    out + if s.inset { " inset" } else { "" }
}

pub(crate) fn shape(c: &ClipPath) -> String {
    let radius = |r: &ShapeRadius| match r {
        ShapeRadius::ClosestSide => "closest-side".into(),
        ShapeRadius::FarthestSide => "farthest-side".into(),
        ShapeRadius::Length(l) => length(l),
    };
    let rule = |evenodd: bool| if evenodd { "evenodd, " } else { "" };
    match c {
        ClipPath::Inset(sides, corners) => {
            let mut out = format!("inset({}", four(&sides.each_ref().map(length)));
            if corners
                .iter()
                .any(|c| c.x != LengthPercentage::ZERO || c.y != LengthPercentage::ZERO)
            {
                let x = four(&corners.each_ref().map(|c| length(&c.x)));
                let y = four(&corners.each_ref().map(|c| length(&c.y)));
                let _ = match x == y {
                    true => write!(out, " round {x}"),
                    false => write!(out, " round {x} / {y}"),
                };
            }
            out + ")"
        }
        ClipPath::Circle(ShapeRadius::ClosestSide, p) => format!("circle(at {})", position(p)),
        ClipPath::Circle(r, p) => format!("circle({} at {})", radius(r), position(p)),
        ClipPath::Ellipse([ShapeRadius::ClosestSide, ShapeRadius::ClosestSide], p) => {
            format!("ellipse(at {})", position(p))
        }
        ClipPath::Ellipse([x, y], p) => {
            format!("ellipse({} {} at {})", radius(x), radius(y), position(p))
        }
        ClipPath::Polygon(points, r) => {
            let points = all(points, ", ", |p| {
                format!("{} {}", length(&p.0), length(&p.1))
            });
            format!("polygon({}{points})", rule(*r))
        }
        ClipPath::Path(d, r) => format!("path({}\"{d}\")", rule(*r)),
        ClipPath::Fragment(url) => format!("url({})", string(url)),
        ClipPath::Other => "none".into(),
    }
}

pub(crate) fn string(s: &str) -> String {
    let mut out = String::new();
    // Writing to a string does not fail.
    let _ = cssparser::serialize_string(s, &mut out);
    out
}

fn counter_style(s: &ListStyleType) -> String {
    match s {
        ListStyleType::None => "none",
        ListStyleType::Disc => "disc",
        ListStyleType::Circle => "circle",
        ListStyleType::Square => "square",
        ListStyleType::Decimal => "decimal",
        ListStyleType::DecimalLeadingZero => "decimal-leading-zero",
        ListStyleType::LowerAlpha => "lower-alpha",
        ListStyleType::UpperAlpha => "upper-alpha",
        ListStyleType::LowerRoman => "lower-roman",
        ListStyleType::UpperRoman => "upper-roman",
        ListStyleType::LowerGreek => "lower-greek",
        ListStyleType::DisclosureOpen => "disclosure-open",
        ListStyleType::DisclosureClosed => "disclosure-closed",
        ListStyleType::String(s) => return string(s),
        ListStyleType::Named(n) => return ident(n),
    }
    .into()
}

fn stops(list: &[ColorStop], current: Rgba, turn: bool) -> String {
    let place = |p: &LengthPercentage| match p {
        LengthPercentage::Percent(f) if turn => format!("{}deg", number(f * 360.0)),
        p => length(p),
    };
    all(list, ", ", |s| {
        let mut out = rgba(s.color.resolve(current));
        if let Some(p) = &s.position {
            out = format!("{out} {}", place(p));
        }
        match s.blend.as_ref().and_then(|b| b.hint.as_ref()) {
            Some(hint) => format!("{out}, {}", place(hint)),
            None => out,
        }
    })
}

/// The space that the colours of a gradient are mixed in, if it is written.
fn space_of(list: &[ColorStop]) -> Option<String> {
    let blend = list.first()?.blend.as_ref()?;
    (!blend.space.is_empty()).then(|| blend.space.to_string())
}

/// An image. The colours are those of the element.
pub(crate) fn image(i: &BackgroundImage, current: Rgba) -> String {
    let kind = |repeating: bool, name: &str| match repeating {
        true => format!("repeating-{name}-gradient("),
        false => format!("{name}-gradient("),
    };
    let half = LengthPercentage::Percent(0.5);
    let at = |p: &Position2D| match p.x == half && p.y == half {
        true => None,
        false => Some(format!("at {}", position(p))),
    };
    let start = |parts: [Option<String>; 3]| {
        let parts: Vec<String> = parts.into_iter().flatten().collect();
        match parts.is_empty() {
            true => String::new(),
            false => parts.join(" ") + ", ",
        }
    };
    match i {
        BackgroundImage::None | BackgroundImage::Unsupported => "none".into(),
        BackgroundImage::Url(u, _) => format!("url({})", string(u)),
        BackgroundImage::LinearGradient(g) => {
            let to = match g.direction {
                GradientDirection::Angle(180.0) => None,
                GradientDirection::Angle(a) => Some(format!("{}deg", number(a))),
                GradientDirection::Corner(right, bottom) => Some(format!(
                    "to {} {}",
                    if right { "right" } else { "left" },
                    if bottom { "bottom" } else { "top" }
                )),
            };
            let to = start([to, space_of(&g.stops), None]);
            let stops = stops(&g.stops, current, false);
            format!("{}{to}{stops})", kind(g.repeating, "linear"))
        }
        BackgroundImage::RadialGradient(g) => {
            let circle = if g.circle { "circle" } else { "" };
            let named = |s: &str| format!("{circle} {s}").trim().to_owned();
            let size = match &g.size {
                RadialSize::FarthestCorner => circle.to_owned(),
                RadialSize::ClosestSide => named("closest-side"),
                RadialSize::ClosestCorner => named("closest-corner"),
                RadialSize::FarthestSide => named("farthest-side"),
                RadialSize::Radii(x, _) if g.circle => length(x),
                RadialSize::Radii(x, y) => format!("{} {}", length(x), length(y)),
            };
            let size = Some(size).filter(|s| !s.is_empty());
            let start = start([size, at(&g.position), space_of(&g.stops)]);
            let stops = stops(&g.stops, current, false);
            format!("{}{start}{stops})", kind(g.repeating, "radial"))
        }
        BackgroundImage::ConicGradient(g) => {
            let from = (g.from != 0.0).then(|| format!("from {}deg", number(g.from)));
            let start = start([from, at(&g.position), space_of(&g.stops)]);
            let stops = stops(&g.stops, current, true);
            format!("{}{start}{stops})", kind(g.repeating, "conic"))
        }
    }
}

pub(crate) fn none_or<T>(list: &[T], sep: &str, f: impl Fn(&T) -> String) -> String {
    match list {
        [] => "none".into(),
        list => all(list, sep, f),
    }
}

/// The computed value of a longhand as text, where that does not need the
/// layout. `None` for unknown properties and for a few whose values nobody
/// has asked for yet, like gradients.
pub fn property_value(style: &ComputedStyle, property: &str) -> Option<String> {
    if let Some(v) = grid_value(style, property) {
        return Some(v);
    }
    if property.eq_ignore_ascii_case("white-space-collapse") {
        let shown = match style.text.white_space {
            WhiteSpace::Normal | WhiteSpace::Nowrap => "collapse",
            WhiteSpace::Pre | WhiteSpace::PreWrap => "preserve",
            WhiteSpace::PreLine => "preserve-breaks",
            WhiteSpace::BreakSpaces => "break-spaces",
        };
        return Some(shown.into());
    }
    let (id, logical) = match Property::look_up(property)? {
        (Property::Long(id), logical) => (id, logical),
        // Of the sides of the text only for text that runs as usual.
        (Property::Short(s), logical) => {
            let flow = Flow {
                mode: style.text.writing_mode,
                direction: style.text.direction,
            };
            let first = s.longhands().first().copied()?;
            return match logical && flow.physical(first) != first {
                true => None,
                false => crate::short_text::shorthand_value(style, s),
            };
        }
    };
    let flow = Flow {
        mode: style.text.writing_mode,
        direction: style.text.direction,
    };
    long_value(style, if logical { flow.physical(id) } else { id })
}

/// The same for a longhand.
pub(crate) fn long_value(style: &ComputedStyle, id: PropertyId) -> Option<String> {
    if id.name().starts_with("grid-") || id == PropertyId::FitTolerance {
        return grid_value(style, id.name());
    }
    if let Some(text) = crate::color::exact_text(style, id) {
        return Some(text);
    }
    value_text(style, style.value(id))
}

/// A value as if it was one of this style.
pub(crate) fn value_text(style: &ComputedStyle, value: Value) -> Option<String> {
    let current = style.text.color;
    let color = |c: Color| rgba(c.resolve(current));
    macro_rules! texts {
        ($value:expr; $($($id:ident)|+ ($v:pat) => $e:expr;)*) => {
            match $value {
                $($(Value::$id($v) => $e,)+)*
                _ => return None,
            }
        };
    }
    let seconds = |l: &List<Time>| match &**l {
        [] => "0s".into(),
        l => all(l, ", ", |t| format!("{}s", number((t.0 / 1000.0) as f32))),
    };
    let words = |v: Vec<&'static str>, initial: &str| match v.is_empty() {
        true => initial.to_owned(),
        false => v.join(", "),
    };
    macro_rules! keywords {
        ($l:expr, $initial:literal) => {
            words($l.iter().map(|k| k.as_str()).collect(), $initial)
        };
    }
    // As it was written.
    let side = |is_any: bool, shift: u8| match style.rare.flow_sides >> shift & 3 {
        1 if is_any => Some("inline-start"),
        2 if is_any => Some("inline-end"),
        _ => None,
    };
    Some(texts! { value;
        Display(v) => v.as_str().into();
        Position(v) => v.as_str().into();
        Float(v) => side(v != Float::None, 0).unwrap_or(v.as_str()).into();
        Clear(v) => side(v != Clear::None, 2).unwrap_or(v.as_str()).into();
        Visibility(v) => v.as_str().into();
        OverflowX | OverflowY(v) => v.as_str().into();
        BoxSizing(v) => v.as_str().into();
        ContentVisibility(v) => v.as_str().into();
        BorderCollapse(v) => v.as_str().into();
        FlexDirection(v) => v.as_str().into();
        FlexWrap(v) => v.as_str().into();
        ObjectFit(v) => v.as_str().into();
        PointerEvents(v) => v.as_str().into();
        MixBlendMode(v) => v.as_str().into();
        TextTransform(v) => v.as_str().into();
        JustifyContent | JustifyItems | JustifySelf | AlignContent | AlignItems
        | AlignSelf(v) => v.computed().as_str().into();
        BorderTopStyle | BorderRightStyle | BorderBottomStyle | BorderLeftStyle | ColumnRuleStyle
        | OutlineStyle(v) => v.as_str().into();
        BoxPack(v) => v.as_str().into();
        BoxAlign(v) => v.as_str().into();
        BoxOrient(v) => v.as_str().into();
        TextOverflow(v) => match v {
            crate::values::TextOverflow::Clip => "clip".into(),
            crate::values::TextOverflow::Ellipsis => "ellipsis".into(),
            crate::values::TextOverflow::String(s) => string(&s),
        };
        BlockEllipsis(v) => match v.as_deref() {
            None => "no-ellipsis".into(),
            Some("\u{2026}") => "ellipsis".into(),
            Some(s) => string(s),
        };
        Continue(v) => v.as_str().into();
        TextDecorationSkipInk | TextAlignLast | TextJustify | TextRendering | LineBreak | FontKerning | FontOpticalSizing | FontVariantAlternates | FontVariantPosition | FontVariantEmoji | InterpolateSize | PrintColorAdjust | ForcedColorAdjust | FontSmoothing | TextSecurity | Resize | OverflowAnchor | FieldSizing | TransformStyle | BackfaceVisibility | TransformBox | BoxDecorationBreak | TextBoxTrim | MaskBorderMode | VectorEffect | MaskType | BaselineSource(v) => v.as_str().into();
        ColorScheme | TextEmphasisStyle | TextEmphasisColor | TextEmphasisPosition | TextFillColor | TextStrokeColor | HangingPunctuation | TextBoxEdge | Orphans | Widows | FontVariantLigatures | FontVariantNumeric | FontVariantEastAsian | FontSizeAdjust | InitialLetter | FontPalette | TextSizeAdjust | HyphenateLimitChars | TapHighlightColor | TouchAction | BorderImageSource | BorderImageSlice | BorderImageWidth | BorderImageOutset | BorderImageRepeat | MaskBorderSource | MaskBorderSlice | MaskBorderWidth | MaskBorderOutset | MaskBorderRepeat | OffsetPath | OffsetDistance | OffsetRotate | OffsetPosition | TextDecorationInset | OverflowClipMargin | Zoom | ShapeOutside | ShapeMargin | ShapeImageThreshold(v) => crate::more::Show::show(&v, current);
        PerspectiveOrigin(v) => position(&v);
        CaretColor(v) => v.map_or("auto".into(), color);
        TextUnderlineOffset(v) => v.map_or("auto".into(), |v| length(&v));
        TextStrokeWidth(v) => px(v);
        FontFeatureSettings(v) => crate::more::settings_text(&v, true);
        FontVariationSettings(v) => crate::more::settings_text(&v, false);
        FontLanguageOverride(v) => v.map_or("normal".into(), |v| string(&v));
        HyphenateCharacter(v) => v.map_or("auto".into(), |v| string(&v));
        AnchorName(v) => crate::anchor::anchor_name_text(&v);
        AnchorScope(v) => v.to_css();
        PositionAnchor(v) => v.to_css();
        PositionArea(v) => v.to_css();
        PositionVisibility(v) => v.to_css();
        PositionTryOrder(v) => v.as_str().into();
        PositionTryFallbacks(v) => crate::anchor::fallbacks_text(&v);
        ViewTransitionName(v) => v.map_or("none".into(), |v| ident(&v));
        Perspective(v) => v.map_or("none".into(), px);
        BackgroundBlendMode(v) => keywords!(v, "normal");
        OffsetAnchor(v) => v.map_or("auto".into(), |v| position(&v));
        ScrollBehavior | ScrollbarGutter | TextUnderlinePosition | ScrollSnapStop | ScrollbarWidth | OverscrollBehaviorX | OverscrollBehaviorY
        | ContainerType | FontVariantCaps | ImageRendering | ListStylePosition | ColumnFill | ColumnSpan | CaptionSide | EmptyCells | TableLayout | Hyphens
        | OverflowWrap | TextAlign | TextWrapMode | TextWrapStyle | WhiteSpace | WordBreak
        | TextDecorationStyle | Cursor | UserSelect | Direction | TextCombineUpright
        | TextOrientation | UnicodeBidi | WritingMode | FontStyle | BreakBefore | BreakAfter
        | BreakInside | Appearance | FontSynthesisWeight | FontSynthesisStyle
        | FontSynthesisSmallCaps(v) => v.as_str().into();
        FontFamily(v) => crate::short_text::families(&v);
        MaskComposite(v) => keywords!(v, "add");
        BackgroundAttachment(v) => keywords!(v, "scroll");
        BackgroundOrigin(v) => keywords!(v, "padding-box");
        BackgroundClip | MaskOrigin | MaskClip(v) => keywords!(v, "border-box");
        BackgroundRepeat | MaskRepeat(v) => match &*v {
            [] => "repeat".into(),
            v => all(v, ", ", |r| match (r.x, r.y) {
                (RepeatMode::Repeat, RepeatMode::NoRepeat) => "repeat-x".into(),
                (RepeatMode::NoRepeat, RepeatMode::Repeat) => "repeat-y".into(),
                (x, y) => pair(x.as_str().into(), y.as_str().into()),
            }),
        };
        ListStyleImage(v) => v.map_or("none".into(), |u| format!("url({})", string(&u)));
        ListStyleType(v) => counter_style(&v);
        Isolation(v) => if v == Effect::None { "auto" } else { "isolate" }.into();
        Contain(v) => {
            use crate::values::Contain as C;
            let sizes = [(C::SIZE, "size"), (C::INLINE_SIZE, "inline-size")];
            let size = sizes.into_iter().find(|s| v.has(s.0));
            let rest = [(C::LAYOUT, "layout"), (C::STYLE, "style"), (C::PAINT, "paint")];
            let rest: Vec<_> = rest.into_iter().filter(|r| v.has(r.0)).collect();
            match (size, rest.len()) {
                (Some((C::SIZE, _)), 3) => "strict".into(),
                (None, 3) => "content".into(),
                (None, 0) => "none".into(),
                _ => size.iter().chain(&rest).map(|r| r.1).collect::<Vec<_>>().join(" "),
            }
        };
        ContainerName(v) => match &v.0 {
            None => "none".into(),
            Some(n) => all(n, " ", |n| ident(n)),
        };
        ContainIntrinsicWidth | ContainIntrinsicHeight(v) => {
            let size = v.px().map_or("none".into(), px);
            if v.is_auto() { format!("auto {size}") } else { size }
        };
        Quotes(v) => match v {
            crate::values::Quotes::Auto => "auto".into(),
            crate::values::Quotes::None => "none".into(),
            crate::values::Quotes::Pairs(p) => {
                all(&p, " ", |p| format!("{} {}", string(&p.0), string(&p.1)))
            }
        };
        CounterReset | CounterIncrement | CounterSet(v) => {
            none_or(&v, " ", |c| format!("{} {}", ident(&c.name), c.value))
        };
        Content(v) => match v {
            crate::values::Content::Normal => "normal".into(),
            crate::values::Content::None => "none".into(),
            crate::values::Content::Items(l) => all(&l, " ", |i| match i {
                ContentItem::String(s) => string(s),
                ContentItem::Url(u) => format!("url({})", string(u)),
                ContentItem::Attr(a) => format!("attr({})", ident(a)),
                ContentItem::Counter(n, crate::values::ListStyleType::Decimal) => {
                    format!("counter({})", ident(n))
                }
                ContentItem::Counter(n, s) => {
                    format!("counter({}, {})", ident(n), counter_style(s))
                }
                ContentItem::Counters(n, t, crate::values::ListStyleType::Decimal) => {
                    format!("counters({}, {})", ident(n), string(t))
                }
                ContentItem::Counters(n, t, s) => {
                    format!("counters({}, {}, {})", ident(n), string(t), counter_style(s))
                }
                ContentItem::OpenQuote => "open-quote".into(),
                ContentItem::CloseQuote => "close-quote".into(),
                ContentItem::NoOpenQuote => "no-open-quote".into(),
                ContentItem::NoCloseQuote => "no-close-quote".into(),
            }),
        };
        TextDecorationLine(v) => {
            let all = [
                (v.underline, "underline"),
                (v.overline, "overline"),
                (v.line_through, "line-through"),
            ];
            let said: Vec<_> = all.iter().filter(|a| a.0).map(|a| a.1).collect();
            none_or(&said, " ", |s| (*s).into())
        };
        Clip(v) => v.map_or("auto".into(), |c| {
            let sides = [&c.top, &c.right, &c.bottom, &c.left];
            format!("rect({})", all(&sides, ", ", |s| or_auto(s)))
        });
        ScrollSnapAlign(v) => pair(v.block.as_str().into(), v.inline.as_str().into());
        ScrollSnapType(v) => match v.mandatory {
            true => format!("{} mandatory", v.axis.as_str()),
            false => v.axis.as_str().into(),
        };
        Color(v) => rgba(v);
        BorderTopColor | BorderRightColor | BorderBottomColor | BorderLeftColor | BackgroundColor
        | TextDecorationColor | ColumnRuleColor | OutlineColor(v) => color(v);
        AccentColor(v) => v.map_or("auto".into(), color);
        ScrollbarColor(v) => v.map_or("auto".into(), |v| {
            format!("{} {}", color(v[0]), color(v[1]))
        });
        LetterSpacing(v) => if v == 0.0 { "normal".into() } else { px(v) };
        FontSize | WordSpacing | BorderTopWidth | BorderRightWidth | BorderBottomWidth
        | BorderLeftWidth | ColumnRuleWidth | OutlineWidth | OutlineOffset | ScrollMarginTop
        | ScrollMarginRight | ScrollMarginBottom | ScrollMarginLeft(v) => px(v);
        Opacity | BoxFlex | FlexGrow | FlexShrink(v) => number(v);
        // Less than zero is a distance.
        TabSize(v) => if v < 0.0 { px(-v) } else { number(v) };
        FontWeight(v) => v.to_string();
        FontStretch(v) => format!("{}%", number(v * 100.0));
        Order(v) => v.to_string();
        ZIndex(v) => match v {
            crate::values::ZIndex::Auto => "auto".into(),
            crate::values::ZIndex::Index(i) => i.to_string(),
        };
        ColumnCount(v) => v.map_or("auto".into(), |v| v.to_string());
        LineClamp(v) => match v {
            crate::values::MaxLines::Auto => "auto".into(),
            crate::values::MaxLines::Count(n) => n.to_string(),
            crate::values::MaxLines::CountOrAuto(n) => format!("{n} auto"),
        };
        ColumnWidth | TextDecorationThickness(v) => v.map_or("auto".into(), px);
        MarginTop | MarginRight | MarginBottom | MarginLeft | Top | Right | Bottom | Left
        | ScrollPaddingTop | ScrollPaddingRight | ScrollPaddingBottom
        | ScrollPaddingLeft(v) => or_auto(&v);
        PaddingTop | PaddingRight | PaddingBottom | PaddingLeft | TextIndent(v) => length(&v);
        RowGap(v) => if style.rare.row_gap_normal { "normal".into() } else { length(&v) };
        ColumnGap(v) => if style.rare.column_gap_normal { "normal".into() } else { length(&v) };
        Width | Height | MinWidth | MinHeight | MaxWidth | MaxHeight(v) => size(&v);
        FlexBasis(v) => match v {
            crate::values::FlexBasis::Auto => "auto".into(),
            crate::values::FlexBasis::Content => "content".into(),
            crate::values::FlexBasis::Length(l) => length(&l),
            crate::values::FlexBasis::Size(s) => return value_text(style, Value::Width((*s).clone())),
        };
        LineHeight(v) => match v {
            crate::values::LineHeight::Normal => "normal".into(),
            crate::values::LineHeight::Number(v) => number(v),
            crate::values::LineHeight::Px(v) => px(v),
        };
        VerticalAlign | BaselineShift(v) => match v {
            crate::values::VerticalAlign::Length(l) => length(&l),
            crate::values::VerticalAlign::Baseline => "baseline".into(),
            crate::values::VerticalAlign::Sub => "sub".into(),
            crate::values::VerticalAlign::Super => "super".into(),
            crate::values::VerticalAlign::TextTop => "text-top".into(),
            crate::values::VerticalAlign::TextBottom => "text-bottom".into(),
            crate::values::VerticalAlign::Middle => "middle".into(),
            crate::values::VerticalAlign::Top => "top".into(),
            crate::values::VerticalAlign::Bottom => "bottom".into(),
        };
        BorderSpacing(v) => pair(px(v.x), px(v.y));
        BorderTopLeftRadius | BorderTopRightRadius | BorderBottomRightRadius
        | BorderBottomLeftRadius(v) => pair(length(&v.x), length(&v.y));
        ObjectPosition(v) => position(&v);
        TransformOrigin(v) => {
            let xy = format!("{} {}", length(&v.x), length(&v.y));
            if v.z == 0.0 { xy } else { format!("{xy} {}", px(v.z)) }
        };
        BackgroundPosition | MaskPosition(v) => match &*v {
            [] => "0% 0%".into(),
            v => all(v, ", ", position),
        };
        BackgroundPositionX | BackgroundPositionY | MaskPositionX | MaskPositionY(v) => match &*v {
            [] => "0%".into(),
            v => all(v, ", ", length),
        };
        BackgroundSize | MaskSize(v) => match &*v {
            [] => "auto".into(),
            v => all(v, ", ", |s| match s {
                crate::values::BackgroundSize::Cover => "cover".into(),
                crate::values::BackgroundSize::Contain => "contain".into(),
                crate::values::BackgroundSize::Size(LengthOrAuto::Auto, LengthOrAuto::Auto) => {
                    "auto".into()
                }
                crate::values::BackgroundSize::Size(x, y) => {
                    format!("{} {}", or_auto(x), or_auto(y))
                }
            }),
        };
        BackgroundImage | MaskImage(v) => none_or(&v, ", ", |i| image(i, current));
        BoxShadow(v) => none_or(&v, ", ", |s| shadow(s, current, true));
        TextShadow(v) => none_or(&v, ", ", |s| shadow(s, current, false));
        Filter | BackdropFilter(v) => none_or(&v, " ", |f| filter(f, current));
        Transform(v) => match v.is_empty() {
            true => "none".into(),
            false => v.texts().join(" "),
        };
        Translate(v) => alone(&v, |op| match op {
            TransformOp::Translate(x, y) if *y == LengthPercentage::ZERO => length(x),
            TransformOp::Translate(x, y) => format!("{} {}", length(x), length(y)),
            op => transform(op),
        });
        Rotate(v) => alone(&v, |op| match op {
            TransformOp::Rotate(a) => format!("{}deg", number(*a)),
            op => transform(op),
        });
        Scale(v) => alone(&v, |op| match op {
            TransformOp::Scale(x, y) => pair(number(*x), number(*y)),
            op => transform(op),
        });
        ClipPath(v) => v.map_or("none".into(), |c| shape(&c));
        AspectRatio(v) => match (v.auto, v.ratio) {
            (_, None) => "auto".into(),
            (true, Some(r)) => format!("auto {} / 1", number(r)),
            (false, Some(r)) => format!("{} / 1", number(r)),
        };
        AnimationName(v) => none_or(&v, ", ", |n| match n.0.as_deref() {
            None => "none".into(),
            // Only a string can be such a name.
            Some(n) if n.eq_ignore_ascii_case("none")
                || n.eq_ignore_ascii_case("default")
                || crate::parse::is_css_wide(n) => string(n),
            Some(n) => ident(n),
        });
        AnimationDuration | AnimationDelay | TransitionDuration | TransitionDelay(v) => seconds(&v);
        AnimationTimingFunction | TransitionTimingFunction(v) => match &*v {
            [] => "ease".into(),
            v => all(v, ", ", |e| e.to_string()),
        };
        AnimationIterationCount(v) => match &*v {
            [] => "1".into(),
            v => all(v, ", ", |n| match n.is_infinite() {
                true => "infinite".into(),
                false => number(*n),
            }),
        };
        AnimationDirection(v) => keywords!(v, "normal");
        AnimationFillMode(v) => keywords!(v, "none");
        AnimationPlayState(v) => keywords!(v, "running");
        AnimationComposition(v) => keywords!(v, "replace");
        AnimationTimeline(v) => crate::timelines::timelines_text(&v);
        ScrollTimelineName | ViewTimelineName | TimelineScope(v) => crate::timelines::names_text(&v);
        ScrollTimelineAxis | ViewTimelineAxis(v) => keywords!(v, "block");
        ViewTimelineInset(v) => crate::timelines::insets_text(&v);
        AnimationRangeStart(v) => range_edges(&v, 0.0);
        AnimationRangeEnd(v) => range_edges(&v, 1.0);
        TransitionBehavior(v) => keywords!(v, "normal");
        TransitionProperty(v) => match &*v {
            [] => "all".into(),
            v => all(v, ", ", |p| match p {
                crate::motion::TransitionProperty::None => "none".into(),
                crate::motion::TransitionProperty::All => "all".into(),
                crate::motion::TransitionProperty::Named(n) => ident(n),
            }),
        };
    })
}

/// A colour for a custom property.
pub(crate) fn color(c: Rgba) -> String {
    rgba(c)
}

/// A length or percentage for a custom property.
pub(crate) fn length_text(l: &LengthPercentage) -> String {
    length(l)
}

/// A number with a unit for a custom property.
pub(crate) fn with_unit(v: f32, unit: &str) -> String {
    format!("{}{unit}", number(v))
}
