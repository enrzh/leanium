//! Computed values as text, for `getComputedStyle`.

use std::fmt::Write;

use crate::motion::Time;
use crate::properties::{ComputedStyle, Value};
use crate::shorthands::Property;
use crate::values::*;

fn number(v: f32) -> String {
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

fn all<T>(list: &[T], sep: &str, f: impl Fn(&T) -> String) -> String {
    list.iter().map(f).collect::<Vec<_>>().join(sep)
}

fn calc(node: &CalcNode) -> String {
    match node {
        CalcNode::Linear { px, percent } => {
            let sign = if *px < 0.0 { '-' } else { '+' };
            format!("{}% {sign} {}px", number(percent * 100.0), number(px.abs()))
        }
        CalcNode::Sum(v) => all(v, " + ", |n| format!("({})", calc(n))),
        CalcNode::Scale(f, n) => format!("{} * ({})", number(*f), calc(n)),
        CalcNode::Min(v) => format!("min({})", all(v, ", ", calc)),
        CalcNode::Max(v) => format!("max({})", all(v, ", ", calc)),
        CalcNode::Within(Within::FitContent, l) => format!("fit-content({})", length(l)),
        CalcNode::Within(Within::Stretch, l) => format!("stretch({})", length(l)),
    }
}

fn length(l: &LengthPercentage) -> String {
    match l {
        LengthPercentage::Px(v) => format!("{}px", number(*v)),
        LengthPercentage::Percent(f) => format!("{}%", number(f * 100.0)),
        LengthPercentage::Calc(n) => match &**n {
            n @ (CalcNode::Min(_) | CalcNode::Max(_) | CalcNode::Within(..)) => calc(n),
            n => format!("calc({})", calc(n)),
        },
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

fn position(p: &Position2D) -> String {
    format!("{} {}", length(&p.x), length(&p.y))
}

/// Values of which the second is left out if it is like the first.
fn pair(a: String, b: String) -> String {
    match a == b {
        true => a,
        false => format!("{a} {b}"),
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

fn shape(c: &ClipPath) -> String {
    let radius = |r: &ShapeRadius| match r {
        ShapeRadius::ClosestSide => "closest-side".into(),
        ShapeRadius::FarthestSide => "farthest-side".into(),
        ShapeRadius::Length(l) => length(l),
    };
    let rule = |evenodd: bool| if evenodd { "evenodd, " } else { "" };
    match c {
        ClipPath::Inset(sides, corners) => {
            let mut out = format!("inset({}", all(sides, " ", length));
            if corners
                .iter()
                .any(|c| c.x != LengthPercentage::ZERO || c.y != LengthPercentage::ZERO)
            {
                let x = all(corners, " ", |c| length(&c.x));
                let y = all(corners, " ", |c| length(&c.y));
                let _ = write!(out, " round {x} / {y}");
            }
            out + ")"
        }
        ClipPath::Circle(r, p) => format!("circle({} at {})", radius(r), position(p)),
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
        ClipPath::Other => "none".into(),
    }
}

fn none_or<T>(list: &[T], sep: &str, f: impl Fn(&T) -> String) -> String {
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
    let Some((Property::Long(id), _)) = Property::look_up(property) else {
        return None;
    };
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
    Some(texts! { style.value(id);
        Display(v) => v.as_str().into();
        Position(v) => v.as_str().into();
        Float(v) => v.as_str().into();
        Clear(v) => v.as_str().into();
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
        | AlignSelf(v) => v.as_str().into();
        BorderTopStyle | BorderRightStyle | BorderBottomStyle | BorderLeftStyle | ColumnRuleStyle
        | OutlineStyle(v) => v.as_str().into();
        TextAlignLast(v) => v.as_str().into();
        TextJustify(v) => v.as_str().into();
        LineBreak(v) => v.as_str().into();
        TextBoxTrim(v) => v.as_str().into();
        BoxOrient(v) => v.as_str().into();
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
        Opacity | FlexGrow | FlexShrink(v) => number(v);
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
        LineClamp(v) => v.map_or("none".into(), |v| v.to_string());
        ColumnWidth | TextDecorationThickness(v) => v.map_or("auto".into(), px);
        MarginTop | MarginRight | MarginBottom | MarginLeft | Top | Right | Bottom | Left
        | ScrollPaddingTop | ScrollPaddingRight | ScrollPaddingBottom
        | ScrollPaddingLeft(v) => or_auto(&v);
        PaddingTop | PaddingRight | PaddingBottom | PaddingLeft | TextIndent(v) => length(&v);
        RowGap(v) => if style.rare.row_gap_normal { "normal".into() } else { length(&v) };
        ColumnGap(v) => if style.rare.column_gap_normal { "normal".into() } else { length(&v) };
        Width | Height | MinWidth | MinHeight | MaxWidth | MaxHeight(v) => match v {
            Size::Auto => "auto".into(),
            Size::None => "none".into(),
            Size::MinContent => "min-content".into(),
            Size::MaxContent => "max-content".into(),
            Size::Length(l) => length(&l),
            #[allow(unreachable_patterns)]
            _ => return None,
        };
        FlexBasis(v) => match v {
            crate::values::FlexBasis::Auto => "auto".into(),
            crate::values::FlexBasis::Content => "content".into(),
            crate::values::FlexBasis::Length(l) => length(&l),
            _ => return None,
        };
        LineHeight(v) => match v {
            crate::values::LineHeight::Normal => "normal".into(),
            crate::values::LineHeight::Number(v) => number(v),
            crate::values::LineHeight::Px(v) => px(v),
        };
        VerticalAlign(v) => match v {
            crate::values::VerticalAlign::Length(l) => length(&l),
            _ => return None,
        };
        BorderSpacing(v) => format!("{} {}", px(v.x), px(v.y));
        BorderTopLeftRadius | BorderTopRightRadius | BorderBottomRightRadius
        | BorderBottomLeftRadius(v) => pair(length(&v.x), length(&v.y));
        TransformOrigin | ObjectPosition(v) => position(&v);
        BackgroundPosition | MaskPosition(v) => match &*v {
            [] => "0% 0%".into(),
            v => all(v, ", ", position),
        };
        BackgroundSize | MaskSize(v) => match &*v {
            [] => "auto".into(),
            v => all(v, ", ", |s| match s {
                crate::values::BackgroundSize::Cover => "cover".into(),
                crate::values::BackgroundSize::Contain => "contain".into(),
                crate::values::BackgroundSize::Size(x, LengthOrAuto::Auto) => or_auto(x),
                crate::values::BackgroundSize::Size(x, y) => {
                    format!("{} {}", or_auto(x), or_auto(y))
                }
            }),
        };
        BoxShadow(v) => none_or(&v, ", ", |s| shadow(s, current, true));
        TextShadow(v) => none_or(&v, ", ", |s| shadow(s, current, false));
        Filter | BackdropFilter(v) => none_or(&v, " ", |f| filter(f, current));
        Transform(v) => none_or(&v, " ", transform);
        Translate(v) => none_or(&v, " ", |op| match op {
            TransformOp::Translate(x, y) if *y == LengthPercentage::ZERO => length(x),
            TransformOp::Translate(x, y) => format!("{} {}", length(x), length(y)),
            op => transform(op),
        });
        Rotate(v) => none_or(&v, " ", |op| match op {
            TransformOp::Rotate(a) => format!("{}deg", number(*a)),
            op => transform(op),
        });
        Scale(v) => none_or(&v, " ", |op| match op {
            TransformOp::Scale(x, y) => pair(number(*x), number(*y)),
            op => transform(op),
        });
        ClipPath(v) => v.map_or("none".into(), |c| shape(&c));
        AspectRatio(v) => match (v.auto, v.ratio) {
            (_, None) => "auto".into(),
            (true, Some(r)) => format!("auto {} / 1", number(r)),
            (false, Some(r)) => format!("{} / 1", number(r)),
        };
        AnimationName(v) => none_or(&v, ", ", |n| n.0.as_deref().map_or("none".into(), ident));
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
