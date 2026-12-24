//! `getComputedStyle` values from `lean_style`'s computed styles.
//!
//! Covers what scripts ask for most, the rest as `lean_style` writes it.
//! Properties that neither knows read as the empty string.

use lean_paint::Affine;
use lean_style::{
    ComputedStyle, Display, LengthOrAuto, LengthPercentage, LineHeight, Position, TransformOp,
};

/// What layout has made of an element, as far as it is known.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Used {
    /// The size of the border box.
    pub size: Option<(f32, f32)>,
    /// Top, right, bottom and left.
    pub padding: Option<[f32; 4]>,
    /// The size of what margins and insets in percent refer to.
    pub around: Option<(f32, f32)>,
}

fn px(v: f32) -> String {
    // At most a few decimals, as browsers print.
    let v = (f64::from(v) * 1000.0).round() / 1000.0;
    format!("{}px", if v == 0.0 { 0.0 } else { v })
}

fn number(v: f32) -> String {
    let v = (f64::from(v) * 1e5).round() / 1e5;
    v.to_string()
}

/// Four sides, shortened as in `margin: 1px 2px`.
fn sides([t, r, b, l]: [String; 4]) -> String {
    if t == r && t == b && t == l {
        t
    } else if t == b && r == l {
        format!("{t} {r}")
    } else if r == l {
        format!("{t} {r} {b}")
    } else {
        format!("{t} {r} {b} {l}")
    }
}

const SIDES: [&str; 4] = ["top", "right", "bottom", "left"];

/// The side in the name of a property such as `margin-left`.
fn side_of(property: &str, of: &str) -> Option<usize> {
    let side = property.strip_prefix(of)?;
    SIDES.iter().position(|s| *s == side)
}

fn is_relative(l: &LengthPercentage) -> bool {
    !matches!(l, LengthPercentage::Px(_))
}

fn paddings(s: &ComputedStyle) -> [&LengthPercentage; 4] {
    let l = &s.layout;
    [&l.padding_top, &l.padding_right, &l.padding_bottom, &l.padding_left]
}

fn margins(s: &ComputedStyle) -> [&LengthOrAuto; 4] {
    let l = &s.layout;
    [&l.margin_top, &l.margin_right, &l.margin_bottom, &l.margin_left]
}

fn insets(s: &ComputedStyle) -> [&LengthOrAuto; 4] {
    let l = &s.layout;
    [&l.top, &l.right, &l.bottom, &l.left]
}

/// Whether the inset of a side is a part of something with a known size. The
/// height around a box that is not taken out of the flow may depend on it.
fn has_basis(s: &ComputedStyle, side: usize) -> bool {
    match s.layout.position {
        Position::Absolute | Position::Fixed => true,
        Position::Relative | Position::Sticky => side % 2 == 1,
        _ => false,
    }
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

/// Whether the value of a property depends on the layout.
pub(crate) fn is_sized(s: &ComputedStyle, property: &str) -> bool {
    let depends = |l: &LengthOrAuto| matches!(l, LengthOrAuto::Length(l) if is_relative(l));
    match property {
        "width" | "height" => true,
        "transform" => {
            let mut ops = s.rare.transform.iter();
            ops.any(|o| matches!(o, TransformOp::Translate(x, y) if is_relative(x) || is_relative(y)))
        }
        "padding" => paddings(s).into_iter().any(is_relative),
        "margin" => margins(s).into_iter().any(depends),
        _ => {
            side_of(property, "padding-").is_some_and(|i| is_relative(paddings(s)[i]))
                || side_of(property, "margin-").is_some_and(|i| depends(margins(s)[i]))
                || side_of(property, "").is_some_and(|i| has_basis(s, i) && depends(insets(s)[i]))
        }
    }
}

/// The value of `property`: what layout has made of it where scripts want to
/// have that, and otherwise what `lean_style` says. `moves` is whether
/// animations and transitions take place: scripts wait for the end of those
/// that do.
pub(crate) fn computed_value(s: &ComputedStyle, property: &str, used: Used, moves: bool) -> Option<String> {
    if property.starts_with("--") {
        return s.custom_property(property).map(|v| v.trim().to_owned());
    }
    used_value(s, property, used, moves).or_else(|| lean_style::property_value(s, property))
}

fn used_value(s: &ComputedStyle, property: &str, used: Used, moves: bool) -> Option<String> {
    let (l, v, r) = (&*s.layout, &*s.visual, &*s.rare);
    // Those of a text have no sizes of their own.
    let is_box = !matches!(l.display, Display::Inline | Display::None | Display::Contents);
    let used_size = |across: bool| {
        let (w, h) = used.size.filter(|_| is_box)?;
        let outer = if across { w } else { h };
        if l.box_sizing.as_str() == "border-box" {
            return Some(px(outer));
        }
        let own = |i: usize| used.padding.map_or_else(|| paddings(s)[i].resolve(0.0), |p| p[i]);
        let edges = match across {
            true => own(1) + own(3) + v.border_left_width + v.border_right_width,
            false => own(0) + own(2) + v.border_top_width + v.border_bottom_width,
        };
        Some(px((outer - edges).max(0.0)))
    };
    let padding = |i: usize| match paddings(s)[i] {
        LengthPercentage::Px(v) => Some(px(*v)),
        _ => used.padding.map(|p| px(p[i])),
    };
    // Vertical margins refer to the width as well.
    let resolved = |l: &LengthOrAuto, basis: fn((f32, f32)) -> f32| match l {
        LengthOrAuto::Auto => Some("auto".into()),
        LengthOrAuto::Length(LengthPercentage::Px(v)) => Some(px(*v)),
        LengthOrAuto::Length(l) => used.around.map(|a| px(l.resolve(basis(a)))),
    };
    let margin = |i: usize| resolved(margins(s)[i], |a| a.0);
    let all = |of: &dyn Fn(usize) -> Option<String>| Some(sides([of(0)?, of(1)?, of(2)?, of(3)?]));
    Some(match property {
        "width" => return used_size(true),
        "height" => return used_size(false),
        "padding" => return all(&padding),
        "margin" => return all(&margin),
        "line-height" => match s.text.line_height {
            LineHeight::Number(n) => px(n * s.text.font_size),
            _ => return None,
        },
        "opacity" => number(r.opacity),
        "transform" if !r.transform.is_empty() => {
            let (w, h) = used.size.unwrap_or_default();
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
        "transition-duration" | "transition-delay" | "animation-duration" | "animation-delay" if !moves => "0s".into(),
        "transition-property" if !moves => "all".into(),
        "animation-name" if !moves => "none".into(),
        _ => {
            if let Some(i) = side_of(property, "padding-") {
                return padding(i);
            }
            if let Some(i) = side_of(property, "margin-") {
                return margin(i);
            }
            let i = side_of(property, "").filter(|i| has_basis(s, *i))?;
            return resolved(insets(s)[i], if i % 2 == 1 { |a| a.0 } else { |a| a.1 });
        }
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
        let of = |name, moves| computed_value(s, name, Used { size: Some((100.0, 40.0)), ..Used::default() }, moves).unwrap();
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
            let got = computed_value(s, property, Used { size: Some((100.0, 40.0)), ..Used::default() }, false);
            assert_eq!(got.unwrap_or_default(), want, "{property}");
        }
        assert_eq!(computed_value(s, "width", Used::default(), false).as_deref(), Some("50%"));
    }
}
