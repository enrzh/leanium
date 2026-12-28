//! HTML control values used for intrinsic sizing and painting.

use lean_dom::{atoms as a, Document, NodeId};
use lean_paint::Color;

pub(crate) fn swatch(value: Option<&str>) -> Color {
    let rgb = value
        .and_then(|s| s.strip_prefix('#'))
        .filter(|s| s.len() == 6 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .and_then(|s| u32::from_str_radix(s, 16).ok())
        .unwrap_or(0);
    Color::rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

pub(crate) fn gauge(doc: &Document, node: NodeId) -> (f32, Option<Color>) {
    let number = |name| {
        doc.attr_by_name(node, name)
            .and_then(|s| s.trim().parse::<f64>().ok())
            .filter(|v| v.is_finite())
            .map(|v| v.clamp(f32::MIN as f64, f32::MAX as f64))
    };
    if doc.tag(node) == Some(a::PROGRESS) {
        let max = number("max").filter(|v| *v > 0.0).unwrap_or(1.0);
        let fraction = if doc.attr(node, a::VALUE).is_none() {
            -1.0
        } else {
            (number("value").unwrap_or(0.0) / max).clamp(0.0, 1.0) as f32
        };
        return (fraction, None);
    }
    let min = number("min").unwrap_or(0.0);
    let max = number("max").unwrap_or(1.0).max(min);
    let value = number("value").unwrap_or(0.0).clamp(min, max);
    let low = number("low").unwrap_or(min).clamp(min, max);
    let high = number("high").unwrap_or(max).clamp(low, max);
    let optimum = number("optimum")
        .unwrap_or((min + max) / 2.0)
        .clamp(min, max);
    // A boundary belongs to the better of its two neighbouring regions.
    let grade = if optimum < low {
        u8::from(value > low) + u8::from(value > high)
    } else if optimum > high {
        u8::from(value < high) + u8::from(value < low)
    } else {
        u8::from(value < low || value > high)
    };
    let tint = match grade {
        0 => Color::rgb(16, 124, 16),
        1 => Color::rgb(230, 160, 0),
        _ => Color::rgb(205, 40, 40),
    };
    let fraction = if max > min {
        ((value - min) / (max - min)) as f32
    } else {
        0.0
    };
    (fraction, Some(tint))
}

pub(crate) fn date_pattern(kind: &str) -> &'static str {
    match kind {
        "date" => "YYYY-MM-DD",
        "month" => "YYYY-MM",
        "week" => "YYYY-Www",
        "time" => "hh:mm",
        "datetime-local" => "YYYY-MM-DD hh:mm",
        _ => "",
    }
}

pub(crate) fn contrast(c: Color) -> Color {
    // Relative luminance in linear sRGB. Choose the higher contrast mark.
    let linear = |v: u8| {
        let x = f32::from(v) / 255.0;
        if x <= 0.04045 {
            x / 12.92
        } else {
            ((x + 0.055) / 1.055).powf(2.4)
        }
    };
    if 0.2126 * linear(c.r) + 0.7152 * linear(c.g) + 0.0722 * linear(c.b) > 0.179 {
        Color::BLACK
    } else {
        Color::WHITE
    }
}

/// Text and sizing samples for the closed control. Bound the total amount
/// of option text shaped even for script-generated lists with huge labels.
pub(crate) struct Options {
    pub rows: Option<usize>,
    pub shown: String,
    pub samples: String,
}

pub(crate) fn options(doc: &Document, node: NodeId, custom: bool) -> Options {
    let multiple = doc.attr(node, a::MULTIPLE).is_some();
    let size = doc
        .attr(node, a::SIZE)
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(if multiple { 4 } else { 1 })
        .min(1000);
    let rows = (multiple || size > 1).then_some(size);
    let mut list = Options {
        rows,
        shown: String::new(),
        samples: String::new(),
    };
    let mut chosen = false;
    let mut longest = String::new();
    for (i, o) in doc
        .descendants(node)
        .filter(|&o| doc.tag(o) == Some(a::OPTION))
        .take(5000)
        .enumerate()
    {
        let disabled = doc.attr(o, a::DISABLED).is_some()
            || doc.parent(o).is_some_and(|p| {
                doc.tag(p) == Some(a::OPTGROUP) && doc.attr(p, a::DISABLED).is_some()
            });
        let selected = doc.attr(o, a::SELECTED).is_some();
        let show = match rows {
            Some(n) => i < n,
            None => selected || (!chosen && !disabled && !doc.shows_no_option(node)),
        };
        let own = doc.attr(o, a::LABEL).filter(|s| !custom && !s.is_empty());
        let len = own.map_or_else(
            || {
                doc.children(o)
                    .filter_map(|t| doc.text(t))
                    .map(str::len)
                    .sum::<usize>()
            },
            str::len,
        );
        let sample = i < 128 && list.samples.len() < 32768;
        if !show && !sample && len <= longest.len() {
            continue;
        }
        let text;
        let label = match own {
            Some(label) => label,
            None => {
                text = doc.text_content(o);
                &text
            }
        };
        let label = &label[..crate::build::cut(label, 4096)];
        let label = label.split_ascii_whitespace().collect::<Vec<_>>().join(" ");
        if sample {
            list.samples.push_str(&label);
            list.samples.push('\n');
        }
        if label.len() > longest.len() {
            longest.clone_from(&label);
        }
        if show {
            if rows.is_some() {
                if i > 0 {
                    list.shown.push('\n');
                }
                if selected {
                    list.shown.push_str("✓ ");
                }
                list.shown.push_str(&label);
            } else {
                chosen = true;
                list.shown = label;
            }
        }
    }
    if !list.samples.lines().any(|s| s == longest) {
        list.samples.push_str(&longest);
    }
    if custom && rows.is_none() {
        if let Some(button) = doc
            .first_element_child(node)
            .filter(|&b| doc.tag(b) == Some(a::BUTTON))
        {
            // Use the live selection in place of any parser-time copy.
            let mut shown = String::new();
            for child in doc.children(button).take(128) {
                if shown.len() >= 4096 {
                    break;
                }
                if doc.tag(child) == Some(a::SELECTEDCONTENT) {
                    shown.push_str(&list.shown);
                } else if let Some(text) = doc.text(child) {
                    shown.push_str(&text[..crate::build::cut(text, 4096)]);
                } else {
                    let text = doc.text_content(child);
                    shown.push_str(&text[..crate::build::cut(&text, 4096)]);
                }
            }
            list.shown = shown.split_ascii_whitespace().collect::<Vec<_>>().join(" ");
            list.samples.push('\n');
            list.samples.push_str(&list.shown);
        }
    }
    list
}

/// Fraction of thumb travel, after the HTML range step and bounds.
pub(crate) fn range(doc: &Document, node: NodeId) -> f32 {
    let parse = |s: &str| {
        s.trim()
            .parse::<f64>()
            .ok()
            .filter(|n| n.is_finite() && n.abs() <= 1e100)
    };
    let min = doc.attr(node, a::MIN).and_then(parse);
    let low = min.unwrap_or(0.0);
    let high = doc.attr(node, a::MAX).and_then(parse).unwrap_or(100.0);
    if high <= low {
        return 0.0;
    }
    let mut value = doc
        .current_value(node)
        .and_then(parse)
        .unwrap_or((low + high) * 0.5)
        .clamp(low, high);
    let step = doc.attr_by_name(node, "step").unwrap_or("1").trim();
    if !step.eq_ignore_ascii_case("any") {
        let step = parse(step).filter(|s| *s > 0.0).unwrap_or(1.0);
        let base = min
            .or_else(|| doc.attr(node, a::VALUE).and_then(parse))
            .unwrap_or(0.0);
        let closest = ((value - base) / step + 0.5).floor();
        let mut rounded = base + closest * step;
        let tolerance = 8.0 * f64::EPSILON * low.abs().max(high.abs());
        if rounded > high + tolerance {
            rounded -= step;
        }
        if rounded.is_finite() && rounded >= low - tolerance && rounded <= high + tolerance {
            value = rounded.clamp(low, high);
        }
    }
    ((value - low) / (high - low)) as f32
}
