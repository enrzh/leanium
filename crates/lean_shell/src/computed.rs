//! `getComputedStyle` values from `lean_style`'s computed styles.
//!
//! Covers what scripts ask for most, the rest as `lean_style` writes it.
//! Properties that neither knows read as the empty string.

use lean_paint::Affine;
use lean_style::{
    BackgroundImage, Color, ComputedStyle, Display, LengthOrAuto, LengthPercentage, LineHeight,
    Rgba, Size, TransformOp, ZIndex,
};

fn px(v: f32) -> String {
    // At most a few decimals, as browsers print.
    let v = (f64::from(v) * 1000.0).round() / 1000.0;
    format!("{}px", if v == 0.0 { 0.0 } else { v })
}

fn number(v: f32) -> String {
    let v = (f64::from(v) * 1e5).round() / 1e5;
    v.to_string()
}

fn rgba(c: Rgba) -> String {
    if c.a == 255 {
        format!("rgb({}, {}, {})", c.r, c.g, c.b)
    } else {
        let alpha = (f64::from(c.a) / 255.0 * 1000.0).round() / 1000.0;
        format!("rgba({}, {}, {}, {alpha})", c.r, c.g, c.b)
    }
}

fn length(l: &LengthPercentage) -> Option<String> {
    match l {
        LengthPercentage::Px(v) => Some(px(*v)),
        LengthPercentage::Percent(f) => Some(format!("{}%", number(f * 100.0))),
        LengthPercentage::Calc(_) => None,
    }
}

fn length_or_auto(l: &LengthOrAuto) -> Option<String> {
    match l {
        LengthOrAuto::Auto => Some("auto".into()),
        LengthOrAuto::Length(l) => length(l),
    }
}

fn size(s: &Size) -> Option<String> {
    Some(match s {
        Size::Auto => "auto".into(),
        Size::None => "none".into(),
        Size::Length(l) => return length(l),
        Size::MinContent => "min-content".into(),
        Size::MaxContent => "max-content".into(),
        Size::FitContent => "fit-content".into(),
        Size::Stretch => "stretch".into(),
    })
}

/// Up to four sides, shortened as in `margin: 1px 2px`.
fn sides(values: [Option<String>; 4]) -> Option<String> {
    let [t, r, b, l] = values;
    let (t, r, b, l) = (t?, r?, b?, l?);
    Some(if t == r && t == b && t == l {
        t
    } else if t == b && r == l {
        format!("{t} {r}")
    } else {
        format!("{t} {r} {b} {l}")
    })
}

/// Whether a property has the sizes of the tracks as its value if the element
/// is a grid; if so, whether it is about the rows.
pub(crate) fn tracks(property: &str) -> Option<bool> {
    match property {
        "grid-template-columns" => Some(false),
        "grid-template-rows" => Some(true),
        _ => None,
    }
}

/// Whether the value of a property depends on the size of the box.
pub(crate) fn is_sized(s: &ComputedStyle, property: &str) -> bool {
    let relative = |l: &LengthPercentage| !matches!(l, LengthPercentage::Px(_));
    match property {
        "width" | "height" => true,
        "transform" => {
            let mut ops = s.rare.transform.iter();
            ops.any(|o| matches!(o, TransformOp::Translate(x, y) if relative(x) || relative(y)))
        }
        _ => false,
    }
}

/// The value of `property`. `border_box` is the element's size, if layout is
/// known; it turns `width: auto` into px. `moves` is whether animations and
/// transitions take place: scripts wait for the end of those that do.
pub(crate) fn computed_value(
    s: &ComputedStyle,
    property: &str,
    border_box: Option<(f32, f32)>,
    moves: bool,
) -> Option<String> {
    if property.starts_with("--") {
        return s.custom_property(property).map(|v| v.trim().to_owned());
    }
    let (t, l, v, r) = (&*s.text, &*s.layout, &*s.visual, &*s.rare);
    let color = |c: Color| rgba(c.resolve(t.color));
    let used_size = |axis: usize| {
        let (w, h) = border_box?;
        if matches!(
            l.display,
            Display::Inline | Display::None | Display::Contents
        ) {
            return None;
        }
        let edge = |p: &LengthPercentage| {
            if let LengthPercentage::Px(v) = p {
                *v
            } else {
                0.0
            }
        };
        let outer = if axis == 0 { w } else { h };
        let inset = if l.box_sizing.as_str() == "border-box" {
            0.0
        } else if axis == 0 {
            edge(&l.padding_left)
                + edge(&l.padding_right)
                + v.border_left_width
                + v.border_right_width
        } else {
            edge(&l.padding_top)
                + edge(&l.padding_bottom)
                + v.border_top_width
                + v.border_bottom_width
        };
        Some(px((outer - inset).max(0.0)))
    };
    Some(match property {
        "display" => l.display.as_str().into(),
        "visibility" => t.visibility.as_str().into(),
        "position" => l.position.as_str().into(),
        "float" => l.float.as_str().into(),
        "clear" => l.clear.as_str().into(),
        "box-sizing" => l.box_sizing.as_str().into(),
        "color" => rgba(t.color),
        "background-color" => color(v.background_color),
        "border-top-color" => color(v.border_top_color),
        "border-right-color" => color(v.border_right_color),
        "border-bottom-color" => color(v.border_bottom_color),
        "border-left-color" => color(v.border_left_color),
        "border-top-width" => px(v.border_top_width),
        "border-right-width" => px(v.border_right_width),
        "border-bottom-width" => px(v.border_bottom_width),
        "border-left-width" => px(v.border_left_width),
        "border-top-style" => v.border_top_style.as_str().into(),
        "border-right-style" => v.border_right_style.as_str().into(),
        "border-bottom-style" => v.border_bottom_style.as_str().into(),
        "border-left-style" => v.border_left_style.as_str().into(),
        "font-size" => px(t.font_size),
        "font-weight" => t.font_weight.to_string(),
        "font-style" => t.font_style.as_str().into(),
        "font-family" => {
            use lean_style::FontFamily as F;
            let names: Vec<String> = t
                .font_family
                .iter()
                .map(|f| match f {
                    F::Named(n) if n.contains(|c: char| !(c.is_alphanumeric() || c == '-')) => {
                        format!("\"{n}\"")
                    }
                    F::Named(n) => n.to_string(),
                    F::Serif => "serif".into(),
                    F::SansSerif => "sans-serif".into(),
                    F::Monospace => "monospace".into(),
                    F::Cursive => "cursive".into(),
                    F::Fantasy => "fantasy".into(),
                    F::SystemUi => "system-ui".into(),
                    F::Emoji => "emoji".into(),
                    F::Math => "math".into(),
                })
                .collect();
            names.join(", ")
        }
        "line-height" => match t.line_height {
            LineHeight::Normal => "normal".into(),
            LineHeight::Number(n) => px(n * t.font_size),
            LineHeight::Px(v) => px(v),
        },
        "letter-spacing" if t.letter_spacing == 0.0 => "normal".into(),
        "letter-spacing" => px(t.letter_spacing),
        "text-align" => t.text_align.as_str().into(),
        "text-transform" => t.text_transform.as_str().into(),
        "white-space" => t.white_space.as_str().into(),
        "direction" => t.direction.as_str().into(),
        "cursor" => t.cursor.as_str().into(),
        "width" => return used_size(0).or_else(|| size(&l.width)),
        "height" => return used_size(1).or_else(|| size(&l.height)),
        "min-width" => return size(&l.min_width),
        "min-height" => return size(&l.min_height),
        "max-width" => return size(&l.max_width),
        "max-height" => return size(&l.max_height),
        "margin-top" => return length_or_auto(&l.margin_top),
        "margin-right" => return length_or_auto(&l.margin_right),
        "margin-bottom" => return length_or_auto(&l.margin_bottom),
        "margin-left" => return length_or_auto(&l.margin_left),
        "margin" => {
            return sides(
                [
                    &l.margin_top,
                    &l.margin_right,
                    &l.margin_bottom,
                    &l.margin_left,
                ]
                .map(length_or_auto),
            )
        }
        "padding-top" => return length(&l.padding_top),
        "padding-right" => return length(&l.padding_right),
        "padding-bottom" => return length(&l.padding_bottom),
        "padding-left" => return length(&l.padding_left),
        "padding" => {
            return sides(
                [
                    &l.padding_top,
                    &l.padding_right,
                    &l.padding_bottom,
                    &l.padding_left,
                ]
                .map(length),
            )
        }
        "top" => return length_or_auto(&l.top),
        "right" => return length_or_auto(&l.right),
        "bottom" => return length_or_auto(&l.bottom),
        "left" => return length_or_auto(&l.left),
        "overflow-x" => l.overflow_x.as_str().into(),
        "overflow-y" => l.overflow_y.as_str().into(),
        "overflow" if l.overflow_x == l.overflow_y => l.overflow_x.as_str().into(),
        "overflow" => format!("{} {}", l.overflow_x.as_str(), l.overflow_y.as_str()),
        "z-index" => match l.z_index {
            ZIndex::Auto => "auto".into(),
            ZIndex::Index(n) => n.to_string(),
        },
        "opacity" => number(r.opacity),
        "background-image" => match v.background_image.iter().next() {
            None | Some(BackgroundImage::None) => "none".into(),
            Some(BackgroundImage::Url(u)) => format!("url(\"{u}\")"),
            Some(_) => return None,
        },
        "transform" => {
            if r.transform.is_empty() {
                return Some("none".into());
            }
            let (w, h) = border_box.unwrap_or_default();
            let mut m = Affine::IDENTITY;
            for op in r.transform.iter() {
                let tan = |d: f32| d.to_radians().tan();
                m = m.concat(&match op {
                    TransformOp::Matrix([a, b, c, d, e, f]) => Affine::new(*a, *b, *c, *d, *e, *f),
                    TransformOp::Translate(x, y) => Affine::translate(x.resolve(w), y.resolve(h)),
                    TransformOp::Scale(x, y) => Affine::scale(*x, *y),
                    TransformOp::Rotate(d) => Affine::rotate_degrees(*d),
                    TransformOp::Skew(x, y) => Affine::new(1.0, tan(*y), tan(*x), 1.0, 0.0, 0.0),
                });
            }
            let all = [m.a, m.b, m.c, m.d, m.e, m.f].map(number);
            format!("matrix({})", all.join(", "))
        }
        "flex-direction" => r.flex_direction.as_str().into(),
        "flex-wrap" => r.flex_wrap.as_str().into(),
        "flex-grow" => number(r.flex_grow),
        "flex-shrink" => number(r.flex_shrink),
        "justify-content" => r.justify_content.as_str().into(),
        "align-items" => r.align_items.as_str().into(),
        "order" => r.order.to_string(),
        "row-gap" => return length(&r.row_gap),
        "column-gap" => return length(&r.column_gap),
        "object-fit" => r.object_fit.as_str().into(),
        "appearance" => r.appearance.as_str().into(),
        "transition-duration" | "transition-delay" | "animation-duration" | "animation-delay"
            if !moves =>
        {
            "0s".into()
        }
        "transition-property" if !moves => "all".into(),
        "animation-name" if !moves => "none".into(),
        "pointer-events" | "user-select" => "auto".into(),
        _ => return lean_style::property_value(s, property),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use lean_style::{compute_styles, StyleContext};

    #[test]
    fn what_moves_is_told_where_it_moves() {
        let html = "<style>#a{--x: 3px;transition:opacity .3s ease-in 50ms,width 1s;animation:go 2s infinite;
            transform:translate(50%,10px) scale(2)}</style><div id=a></div>";
        let doc = lean_dom::parse_html(html.as_bytes(), None);
        let map = compute_styles(&doc, &StyleContext::new(800.0, 600.0));
        let node = doc.descendants(doc.root()).find(|n| doc.attr_by_name(*n, "id").is_some()).unwrap();
        let s = map.get(node).unwrap();
        let of = |name, moves| computed_value(s, name, Some((100.0, 40.0)), moves).unwrap();
        assert_eq!(of("transition-duration", true), "0.3s, 1s");
        assert_eq!(of("transition-delay", true), "0.05s, 0s");
        assert_eq!(of("transition-property", true), "opacity, width");
        assert_eq!((of("animation-name", true), of("animation-duration", true)), ("go".into(), "2s".into()));
        assert_eq!((of("animation-name", false), of("transition-duration", false)), ("none".into(), "0s".into()));
        assert_eq!(of("transform", true), "matrix(2, 0, 0, 2, 50, 10)");
        assert_eq!(of("--x", true), "3px");
        assert!(is_sized(s, "transform") && !is_sized(s, "opacity"));
    }

    #[test]
    fn common_properties() {
        let html =
            "<p style='color:#0102037f;font-size:20px;line-height:1.5;margin:1px 2px;padding:3px;\
                    width:50%;font-family:\"A B\",serif;border:1px solid'>";
        let doc = lean_dom::parse_html(html.as_bytes(), None);
        let p = doc
            .descendants(doc.root())
            .find(|&n| doc.tag(n) == Some(lean_dom::atoms::P))
            .unwrap();
        let styles = compute_styles(&doc, &StyleContext::new(800.0, 600.0));
        let s = styles.get(p).unwrap();
        for (property, want) in [
            ("display", "block"),
            ("color", "rgba(1, 2, 3, 0.498)"),
            ("background-color", "rgba(0, 0, 0, 0)"),
            ("line-height", "30px"),
            ("margin", "1px 2px"),
            ("padding", "3px"),
            ("width", "92px"),
            ("font-family", "\"A B\", serif"),
            ("opacity", "1"),
            ("transform", "none"),
            ("nonsense", ""),
        ] {
            let got = computed_value(s, property, Some((100.0, 40.0)), false);
            assert_eq!(got.unwrap_or_default(), want, "{property}");
        }
        assert_eq!(computed_value(s, "width", None, false).as_deref(), Some("50%"));
    }
}
