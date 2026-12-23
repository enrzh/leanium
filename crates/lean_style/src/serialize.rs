//! Computed values as text, for `getComputedStyle`: the grid properties.

use std::fmt::Write;

use crate::properties::ComputedStyle;
use crate::values::*;

fn number(v: f32) -> String {
    let v = (f64::from(v) * 1e4).round() / 1e4;
    // No minus in front of a zero.
    (v + 0.0).to_string()
}

fn ident(name: &str) -> String {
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
