//! The computed values of shorthands as text, made of those of their longhands
//! (CSSOM, 6.7.2).

use crate::motion::RangeEdge;
use crate::parse;
use crate::properties::{ComputedStyle, PropertyId as P, Value};
use crate::serialize::{all, long_value, none_or};
use crate::shorthands::Shorthand;
use crate::values::*;

/// `a / b`, without what is like the initial value.
fn words(parts: &[(&str, &str)], or: &str) -> String {
    let said = parts.iter().filter(|p| p.0 != p.1).map(|p| p.0);
    let said: Vec<&str> = said.collect();
    match said.is_empty() {
        true => or.into(),
        false => said.join(" "),
    }
}

/// One to four values without those that say nothing new.
pub(crate) fn sides(all: &[String]) -> String {
    let same = |a: usize, b: usize| all.get(a) == all.get(b);
    let n = match all.len() {
        4 if !same(1, 3) => 4,
        4 if !same(0, 2) => 3,
        2.. if !same(0, 1) => 2,
        n => n.min(1),
    };
    all[..n].join(" ")
}

/// Rows of comma-separated longhands as a list of whole values.
fn rows(n: usize, one: impl Fn(usize) -> String) -> String {
    (0..n.max(1)).map(one).collect::<Vec<_>>().join(", ")
}

/// Item `i` of a list that repeats, as text.
fn item<T: Clone>(
    list: &List<T>,
    i: usize,
    wrap: impl Fn(List<T>) -> Value,
    s: &ComputedStyle,
) -> Option<String> {
    let one = match list.is_empty() {
        true => List::EMPTY,
        false => vec![list[i % list.len()].clone()].into(),
    };
    crate::serialize::value_text(s, wrap(one))
}

/// The value of a shorthand; `None` if it is not known how to write it.
pub(crate) fn shorthand_value(s: &ComputedStyle, short: Shorthand) -> Option<String> {
    use Shorthand as S;
    let ids = short.longhands();
    let each = || -> Option<Vec<String>> { ids.iter().map(|id| long_value(s, *id)).collect() };
    Some(match short {
        S::Margin
        | S::MarginInline
        | S::MarginBlock
        | S::Padding
        | S::PaddingInline
        | S::PaddingBlock
        | S::Inset
        | S::InsetInline
        | S::InsetBlock
        | S::BorderWidth
        | S::BorderStyle
        | S::BorderColor
        | S::BorderInlineWidth
        | S::BorderInlineStyle
        | S::BorderInlineColor
        | S::BorderBlockWidth
        | S::BorderBlockStyle
        | S::BorderBlockColor
        | S::Overflow
        | S::OverscrollBehavior
        | S::ScrollMargin
        | S::ScrollMarginInline
        | S::ScrollMarginBlock
        | S::ScrollPadding
        | S::ScrollPaddingInline
        | S::ScrollPaddingBlock
        | S::PlaceContent
        | S::PlaceItems
        | S::PlaceSelf
        | S::ContainIntrinsicSize => sides(&each()?),
        S::OldLineClamp => match long_value(s, P::LineClamp)? {
            v if v == "auto" => "none".into(),
            v => v,
        },
        S::ShortLineClamp => {
            let all = each()?;
            if (&*all[0], &*all[2]) == ("auto", "normal") {
                return Some("none".into());
            }
            let kind = if all[2] == "collapse" { "" } else { &all[2] };
            let lines = match (&*all[0], &*all[1]) {
                ("auto", "no-ellipsis") => "",
                (v, _) => v,
            };
            words(&[(lines, ""), (&all[1], "ellipsis"), (kind, "")], "auto")
        }
        S::Gap => sides(&[long_value(s, P::RowGap)?, long_value(s, P::ColumnGap)?]),
        S::RowGap | S::ColumnGap => long_value(s, ids[0])?,
        S::Border | S::BorderInline | S::BorderBlock => {
            // Only if all sides are alike.
            let all = each()?;
            let mut lines = all.chunks(3);
            let first = lines.next()?;
            if !lines.all(|l| l == first) {
                return Some(String::new());
            }
            first.join(" ")
        }
        S::BorderTop | S::BorderRight | S::BorderBottom | S::BorderLeft => each()?.join(" "),
        S::Outline | S::ColumnRule => {
            let all = each()?;
            // A line that is not there needs no word for that.
            let style = if all[1] == "none" { "" } else { &all[1] };
            words(&[(&all[0], ""), (style, ""), (&all[2], "")], "")
        }
        S::BorderRadius => {
            let r = &*s.visual;
            let corners = [
                &r.border_top_left_radius,
                &r.border_top_right_radius,
                &r.border_bottom_right_radius,
                &r.border_bottom_left_radius,
            ];
            let text = crate::serialize::length_text;
            let x = sides(&corners.map(|c| text(&c.x)));
            let y = sides(&corners.map(|c| text(&c.y)));
            match x == y {
                true => x,
                false => format!("{x} / {y}"),
            }
        }
        S::Flex | S::GridRow | S::GridColumn | S::GridArea => match short {
            S::Flex => each()?.join(" "),
            _ => return None,
        },
        S::FlexFlow => {
            let all = each()?;
            words(&[(&all[0], "row"), (&all[1], "nowrap")], "row")
        }
        S::Columns => {
            let all = each()?;
            words(&[(&all[0], "auto"), (&all[1], "auto")], "auto")
        }
        S::TextWrap => {
            let all = each()?;
            words(&[(&all[0], "wrap"), (&all[1], "auto")], "wrap")
        }
        S::WhiteSpace => long_value(s, P::WhiteSpace)?,
        S::TextDecoration => {
            let all = each()?;
            let current = crate::serialize::color(s.text.color);
            let parts = [
                (&*all[0], "none"),
                (&*all[3], "auto"),
                (&*all[1], "solid"),
                (&*all[2], &*current),
            ];
            words(&parts, "none")
        }
        S::TextEmphasis | S::TextStroke => each()?.join(" "),
        S::TextBox => match &*each()? {
            [trim, edge] if edge == "auto" && trim == "none" => "normal".into(),
            [trim, edge] if edge == "auto" => trim.clone(),
            [trim, edge] => {
                let edge = if edge == "text alphabetic" {
                    "alphabetic"
                } else {
                    edge
                };
                words(&[(trim, "trim-both"), (edge, "")], "")
            }
            _ => return None,
        },
        S::PositionTry => {
            let all = each()?;
            words(&[(&all[0], "normal"), (&all[1], "")], "")
        }
        S::Container => {
            let all = each()?;
            match all[1] == "normal" {
                true => all[0].clone(),
                false => format!("{} / {}", all[0], all[1]),
            }
        }
        S::ListStyle => {
            let all = each()?;
            let (kind, place, image) = (&*all[0], &*all[1], &*all[2]);
            let parts = [(place, "outside"), (image, "none"), (kind, "disc")];
            words(&parts, "outside")
        }
        S::FontSynthesis => {
            let on = |v: FontSynthesis| v == FontSynthesis::Auto;
            let t = &*s.text;
            let all = [
                (on(t.font_synthesis_weight), "weight"),
                (on(t.font_synthesis_style), "style"),
                (on(t.font_synthesis_small_caps), "small-caps"),
            ];
            let said: Vec<&str> = all.iter().filter(|a| a.0).map(|a| a.1).collect();
            none_or(&said, " ", |w| (*w).into())
        }
        S::FontVariant => {
            let all = each()?;
            let parts: Vec<_> = all.iter().map(|v| (&**v, "normal")).collect();
            match all[0] == "none" && parts[1..].iter().any(|p| p.0 != p.1) {
                true => String::new(),
                false => words(&parts, "normal"),
            }
        }
        S::Font => font(s)?,
        S::BorderImage | S::MaskBorder => {
            let all = each()?;
            if all[0] == "none" {
                return Some("none".into());
            }
            let start = match short {
                S::BorderImage => ["100%", "1", "0", "stretch"],
                _ => ["0", "auto", "0", "stretch"],
            };
            let mut out = all[0].clone();
            let (width, outset) = (all[2] != start[1], all[3] != start[2]);
            if width || outset || all[1] != start[0] {
                out = format!("{out} {}", all[1]);
            }
            if width || outset {
                out = format!("{out} / {}", if width { &all[2] } else { "" });
            }
            if outset {
                out = format!("{} / {}", out.trim_end(), all[3]);
            }
            for (i, start) in [(4, "stretch"), (5, "alpha")] {
                if all.get(i).is_some_and(|v| v != start) {
                    out = format!("{out} {}", all[i]);
                }
            }
            out
        }
        S::Offset => {
            let all = each()?;
            let mut parts = vec![];
            if all[0] != "normal" {
                parts.push(all[0].clone());
            }
            if all[1] != "none" || parts.is_empty() {
                parts.push(all[1].clone());
                parts.extend(Some(all[2].clone()).filter(|v| v != "0px"));
                parts.extend(Some(all[3].clone()).filter(|v| v != "auto"));
            }
            if all[4] != "auto" {
                parts.push(format!("/ {}", all[4]));
            }
            parts.join(" ")
        }
        S::AnimationRange => {
            let m = s.motion();
            let (starts, ends) = (&m.animation_range_start, &m.animation_range_end);
            if starts.len() != ends.len() {
                return None;
            }
            rows(starts.len(), |i| {
                let edge = |v: &List<RangeEdge>| v.get(i).cloned().unwrap_or(RangeEdge::Normal);
                let (from, to) = (edge(starts), edge(ends));
                let first = item(starts, i, Value::AnimationRangeStart, s).unwrap_or_default();
                // What stands for the end if there is only one value.
                match crate::motion::implied_end(&from) == to {
                    true => first,
                    false => {
                        let last = item(ends, i, Value::AnimationRangeEnd, s).unwrap_or_default();
                        format!("{first} {last}")
                    }
                }
            })
        }
        S::ScrollTimeline => {
            let m = s.motion();
            let (names, axes) = (&m.scroll_timeline_name, &m.scroll_timeline_axis);
            rows(names.len(), |i| {
                let name = item(names, i, Value::ScrollTimelineName, s).unwrap_or_default();
                let axis = item(axes, i, Value::ScrollTimelineAxis, s).unwrap_or_default();
                words(&[(&name, ""), (&axis, "block")], "none")
            })
        }
        S::ViewTimeline => {
            let m = s.motion();
            let (names, axes) = (&m.view_timeline_name, &m.view_timeline_axis);
            rows(names.len(), |i| {
                let name = item(names, i, Value::ViewTimelineName, s).unwrap_or_default();
                let axis = item(axes, i, Value::ViewTimelineAxis, s).unwrap_or_default();
                let less = item(&m.view_timeline_inset, i, Value::ViewTimelineInset, s);
                let less = less.unwrap_or_default();
                words(&[(&name, ""), (&axis, "block"), (&less, "auto")], "none")
            })
        }
        S::Animation => {
            let m = s.motion();
            // The shorthand resets these but cannot say them.
            let normal = |v: &List<RangeEdge>| v.iter().all(|e| *e == RangeEdge::Normal);
            let clock = |t: &crate::timelines::Timeline| *t == crate::timelines::Timeline::Auto;
            if !normal(&m.animation_range_start)
                || !normal(&m.animation_range_end)
                || !m.animation_timeline.iter().all(clock)
            {
                return None;
            }
            let n = m.animation_name.len();
            let one = |i: usize| -> Option<String> {
                let duration = item(&m.animation_duration, i, Value::AnimationDuration, s)?;
                let delay = item(&m.animation_delay, i, Value::AnimationDelay, s)?;
                let time = if delay == "0s" { "0s" } else { "" };
                let easing = &m.animation_timing_function;
                let count = &m.animation_iteration_count;
                Some(words(
                    &[
                        (&duration, time),
                        (&item(easing, i, Value::AnimationTimingFunction, s)?, "ease"),
                        (&delay, "0s"),
                        (&item(count, i, Value::AnimationIterationCount, s)?, "1"),
                        (
                            &item(&m.animation_direction, i, Value::AnimationDirection, s)?,
                            "normal",
                        ),
                        (
                            &item(&m.animation_fill_mode, i, Value::AnimationFillMode, s)?,
                            "none",
                        ),
                        (
                            &item(&m.animation_play_state, i, Value::AnimationPlayState, s)?,
                            "running",
                        ),
                        (
                            &item(&m.animation_name, i, Value::AnimationName, s)?,
                            "none",
                        ),
                    ],
                    "none",
                ))
            };
            rows(n, |i| one(i).unwrap_or_default())
        }
        S::Transition => {
            let m = s.motion();
            let one = |i: usize| -> Option<String> {
                let duration = item(&m.transition_duration, i, Value::TransitionDuration, s)?;
                let delay = item(&m.transition_delay, i, Value::TransitionDelay, s)?;
                let time = if delay == "0s" { "0s" } else { "" };
                let easing = &m.transition_timing_function;
                Some(words(
                    &[
                        (
                            &item(&m.transition_property, i, Value::TransitionProperty, s)?,
                            "all",
                        ),
                        (&duration, time),
                        (
                            &item(easing, i, Value::TransitionTimingFunction, s)?,
                            "ease",
                        ),
                        (&delay, "0s"),
                        (
                            &item(&m.transition_behavior, i, Value::TransitionBehavior, s)?,
                            "normal",
                        ),
                    ],
                    "all",
                ))
            };
            rows(m.transition_property.len(), |i| one(i).unwrap_or_default())
        }
        S::Background => {
            let v = &*s.visual;
            let n = v.background_image.len().max(1);
            let one = |i: usize| -> Option<String> {
                let position = item(&v.background_position, i, Value::BackgroundPosition, s)?;
                let size = item(&v.background_size, i, Value::BackgroundSize, s)?;
                let origin = item(&v.background_origin, i, Value::BackgroundOrigin, s)?;
                let clip = item(&v.background_clip, i, Value::BackgroundClip, s)?;
                let place = place(position, size);
                let boxes = match (&*origin, &*clip) {
                    ("padding-box", "border-box") => String::new(),
                    (a, b) if a == b => origin,
                    _ => format!("{origin} {clip}"),
                };
                let color = long_value(s, P::BackgroundColor)?;
                let color = if i + 1 == n { &*color } else { "" };
                let color = if color == "rgba(0, 0, 0, 0)" {
                    ""
                } else {
                    color
                };
                Some(words(
                    &[
                        (
                            &item(&v.background_image, i, Value::BackgroundImage, s)?,
                            "none",
                        ),
                        (&place, ""),
                        (
                            &item(&v.background_repeat, i, Value::BackgroundRepeat, s)?,
                            "repeat",
                        ),
                        (
                            &item(&v.background_attachment, i, Value::BackgroundAttachment, s)?,
                            "scroll",
                        ),
                        (&boxes, ""),
                        (color, ""),
                    ],
                    "none",
                ))
            };
            rows(n, |i| one(i).unwrap_or_default())
        }
        S::Mask => {
            let v = &*s.rare;
            let one = |i: usize| -> Option<String> {
                let position = item(&v.mask_position, i, Value::MaskPosition, s)?;
                let size = item(&v.mask_size, i, Value::MaskSize, s)?;
                let origin = item(&v.mask_origin, i, Value::MaskOrigin, s)?;
                let clip = item(&v.mask_clip, i, Value::MaskClip, s)?;
                let place = place(position, size);
                let boxes = match (&*origin, &*clip) {
                    ("border-box", "border-box") => String::new(),
                    (a, b) if a == b => origin,
                    _ => format!("{origin} {clip}"),
                };
                Some(words(
                    &[
                        (&item(&v.mask_image, i, Value::MaskImage, s)?, "none"),
                        (&place, ""),
                        (&item(&v.mask_repeat, i, Value::MaskRepeat, s)?, "repeat"),
                        (&boxes, ""),
                        (&item(&v.mask_composite, i, Value::MaskComposite, s)?, "add"),
                    ],
                    "none",
                ))
            };
            rows(v.mask_image.len(), |i| one(i).unwrap_or_default())
        }
        S::GridTemplate | S::Grid | S::All => return None,
    })
}

/// A position, and the size after it if that says something.
fn place(position: String, size: String) -> String {
    match (&*position, &*size) {
        ("0% 0%", "auto") => String::new(),
        (_, "auto") => position,
        _ => format!("{position} / {size}"),
    }
}

/// Empty if there is something that the shorthand cannot say.
fn font(s: &ComputedStyle) -> Option<String> {
    let start = ComputedStyle::default();
    let mut hidden = Shorthand::font_rest().iter().copied();
    let caps = s.text.font_variant_caps;
    let widths = [
        (0.5, "ultra-condensed"),
        (0.625, "extra-condensed"),
        (0.75, "condensed"),
        (0.875, "semi-condensed"),
        (1.0, ""),
        (1.125, "semi-expanded"),
        (1.25, "expanded"),
        (1.5, "extra-expanded"),
        (2.0, "ultra-expanded"),
    ];
    let width = widths.iter().find(|w| w.0 == s.text.font_stretch);
    let old = matches!(caps, FontVariantCaps::Normal | FontVariantCaps::SmallCaps);
    let (Some(width), true, false) = (width, old, hidden.any(|id| s.value(id) != start.value(id)))
    else {
        return Some(String::new());
    };
    let weight = long_value(s, P::FontWeight)?;
    let line = long_value(s, P::LineHeight)?;
    let mut size = long_value(s, P::FontSize)?;
    if line != "normal" {
        size = format!("{size} / {line}");
    }
    let parts = [
        (&*long_value(s, P::FontStyle)?, "normal"),
        (caps.as_str(), "normal"),
        (&*weight, "400"),
        (width.1, ""),
        (&*size, ""),
        (&*long_value(s, P::FontFamily)?, ""),
    ];
    Some(words(&parts, ""))
}

/// Names that need quotes to be those of fonts.
const GENERIC: [&str; 12] = [
    "serif",
    "sans-serif",
    "monospace",
    "cursive",
    "fantasy",
    "system-ui",
    "emoji",
    "math",
    "ui-serif",
    "ui-sans-serif",
    "ui-monospace",
    "ui-rounded",
];

/// A list of words with commas.
pub(crate) fn families(list: &[FontFamily]) -> String {
    all(list, ", ", |f| match f {
        FontFamily::Named(n) => {
            // Names of several words look better with quotes, as they need them
            // sometimes.
            let plain = n
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_'));
            let digit = n.starts_with(|c: char| c.is_ascii_digit());
            let keyword =
                GENERIC.iter().any(|g| n.eq_ignore_ascii_case(g)) || parse::is_css_wide(n);
            match plain && !digit && !keyword && !n.is_empty() {
                true => n.to_string(),
                false => crate::serialize::string(n),
            }
        }
        FontFamily::Serif => "serif".into(),
        FontFamily::SansSerif => "sans-serif".into(),
        FontFamily::Monospace => "monospace".into(),
        FontFamily::Cursive => "cursive".into(),
        FontFamily::Fantasy => "fantasy".into(),
        FontFamily::SystemUi => "system-ui".into(),
        FontFamily::Emoji => "emoji".into(),
        FontFamily::Math => "math".into(),
    })
}
