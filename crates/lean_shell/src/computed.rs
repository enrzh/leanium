//! `getComputedStyle` values from `lean_style`'s computed styles.
//!
//! Covers what scripts ask for most, the rest as `lean_style` writes it.
//! Properties that neither knows read as the empty string.

use lean_dom::{Document, NodeId};
use lean_paint::Affine;
use lean_style::{
    ComputedStyle, Direction, Display, LengthOrAuto, LengthPercentage, LineHeight, Position, StyleMap,
    TransformOp, WritingMode,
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
    /// For a box out of the flow: how far its border box is from the left and from the top of
    /// what it is positioned in.
    pub place: Option<(f32, f32)>,
    /// Whether it is a block among others in the flow, where margins that are `auto`
    /// take what `around` has left.
    pub flows: bool,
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

/// The sides that an inset property is about, also by a logical name: one, start
/// and end, or all four.
fn inset_sides(s: &ComputedStyle, property: &str) -> Option<Vec<usize>> {
    if let Some(i) = side_of(property, "") {
        return Some(vec![i]);
    }
    let name = property.strip_prefix("inset")?;
    let rtl = s.text.direction == Direction::Rtl;
    let (block, inline) = match s.text.writing_mode {
        WritingMode::HorizontalTb => (0, 3),
        WritingMode::VerticalRl | WritingMode::SidewaysRl => (1, 0),
        WritingMode::VerticalLr => (3, 0),
        WritingMode::SidewaysLr => (3, 2),
    };
    let inline = if rtl { across(inline) } else { inline };
    Some(match name {
        "" => vec![0, 1, 2, 3],
        "-block" => vec![block, across(block)],
        "-block-start" => vec![block],
        "-block-end" => vec![across(block)],
        "-inline" => vec![inline, across(inline)],
        "-inline-start" => vec![inline],
        "-inline-end" => vec![across(inline)],
        _ => return None,
    })
}

/// The opposite side.
fn across(side: usize) -> usize {
    (side + 2) % 4
}

fn is_out_of_flow(s: &ComputedStyle) -> bool {
    matches!(s.layout.position, Position::Absolute | Position::Fixed)
}

/// Whether what an inset in percent refers to is known. The height around a box
/// in the flow may depend on what is in it, and then the percentage counts as
/// `auto`; nobody says so here.
fn has_basis(s: &ComputedStyle, side: usize) -> bool {
    is_out_of_flow(s) || s.layout.position != Position::Static && side % 2 == 1
}

/// Whether the resolved value of an inset is not just what is written.
fn is_inset_sized(s: &ComputedStyle, side: usize) -> bool {
    if matches!(s.layout.display, Display::None | Display::Contents) {
        return false;
    }
    match insets(s)[side] {
        LengthOrAuto::Length(l) => is_relative(l) && has_basis(s, side),
        LengthOrAuto::Auto => match s.layout.position {
            Position::Relative => true,
            Position::Absolute | Position::Fixed => true,
            _ => false,
        },
    }
}

/// The used value of an inset, which is its resolved one (CSSOM section 9).
/// `None` if the computed one is: without a box, for `auto` in the flow, and for
/// what is not known here. A box out of the flow with `auto` on both sides is where it would
/// be in the flow.
fn used_inset(s: &ComputedStyle, side: usize, used: Used) -> Option<f32> {
    let (own, other) = (insets(s)[side], insets(s)[across(side)]);
    let along = |v: (f32, f32)| if side % 2 == 1 { v.0 } else { v.1 };
    let value = |l: &LengthPercentage| match l {
        LengthPercentage::Px(v) => Some(*v),
        _ => used.around.filter(|_| has_basis(s, side)).map(|a| l.resolve(along(a))),
    };
    match (own, other) {
        // Also if there are too many: then it is as computed, but for percentages.
        (LengthOrAuto::Length(l), _) => value(l),
        (_, other) if s.layout.position == Position::Relative => {
            used.size?;
            match other {
                LengthOrAuto::Auto => Some(0.0),
                LengthOrAuto::Length(l) => value(l).map(|v| -v),
            }
        }
        (_, LengthOrAuto::Length(l)) if is_out_of_flow(s) => {
            let (around, size) = (used.around?, used.size?);
            // Margins that are `auto` are zero then, and percentages are of the width.
            let margin = |i: usize| margins(s)[i].resolve(around.0).unwrap_or(0.0);
            Some(along(around) - value(l)? - along(size) - margin(side) - margin(across(side)))
        }
        (_, LengthOrAuto::Auto) if is_out_of_flow(s) => {
            let (around, size, place) = (used.around?, used.size?, used.place?);
            let margin = margins(s)[side].resolve(around.0).unwrap_or(0.0);
            // From the top and the left, or from the other two.
            Some(if matches!(side, 0 | 3) { along(place) - margin } else { along(around) - along(place) - along(size) - margin })
        }
        _ => None,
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
    let has_box = !matches!(s.layout.display, Display::None | Display::Contents | Display::Inline);
    let depends = |l: &LengthOrAuto| match l {
        LengthOrAuto::Length(l) => is_relative(l),
        LengthOrAuto::Auto => has_box,
    };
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
                || inset_sides(s, property).is_some_and(|all| all.into_iter().any(|i| is_inset_sized(s, i)))
        }
    }
}

/// What does not depend on layout alone or on the style of the element: the paint
/// of drawings, and `-lean-bbox` for `getBBox`. `None` for all others.
pub(crate) fn other_value(doc: &Document, styles: &StyleMap, node: NodeId, property: &str) -> Option<Option<String>> {
    if property == "-lean-bbox" {
        return Some(crate::svg_parts::own_box(doc, styles, node));
    }
    crate::svg_parts::paint_value(doc, styles, node, property).map(Some)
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
    let left_over = |i: usize| -> Option<f32> {
        let (around, size) = (used.around.filter(|_| used.flows)?, used.size?);
        if i % 2 == 0 {
            return Some(0.0);
        }
        // Both sides share it.
        let free = around.0 - size.0;
        Some(margins(s)[across(i)].resolve(around.0).map_or(free / 2.0, |other| free - other).max(0.0))
    };
    let margin = |i: usize| match margins(s)[i] {
        LengthOrAuto::Auto => Some(left_over(i).map_or_else(|| "auto".into(), px)),
        LengthOrAuto::Length(LengthPercentage::Px(v)) => Some(px(*v)),
        LengthOrAuto::Length(l) => used.around.map(|a| px(l.resolve(a.0))),
    };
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
            let sides_of = inset_sides(s, property)?;
            let inset = |i: usize| used_inset(s, i, used).map(px).or_else(|| lean_style::property_value(s, SIDES[i]));
            match sides_of[..] {
                [i] => return inset(i),
                [start, end] => {
                    let (start, end) = (inset(start)?, inset(end)?);
                    if start == end { start } else { format!("{start} {end}") }
                }
                _ => return all(&inset),
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use lean_style::{compute_styles, StyleContext};

    #[test]
    fn drawings_have_values() {
        let html = "<svg><rect id=r width=5 height=6 fill=red /></svg>";
        let doc = lean_dom::parse_html(html.as_bytes(), None);
        let map = compute_styles(&doc, &StyleContext::new(800.0, 600.0));
        let of = |name: &str| {
            let n = doc.descendants(doc.root()).find(|n| doc.attr_by_name(*n, "id") == Some("r")).unwrap();
            other_value(&doc, &map, n, name)
        };
        assert_eq!(of("color"), None);
        assert_eq!(of("fill").flatten().as_deref(), Some("rgb(255, 0, 0)"));
        assert_eq!(of("-lean-bbox").flatten().as_deref(), Some("0 0 5 6"));
    }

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

    /// In a box of 400 by 200 there is one of 50 by 20. Each line: its style, the
    /// properties, and their values.
    fn resolves(cases: &[(&str, &str, &str)], used: Used) {
        for (style, properties, want) in cases {
            let doc = lean_dom::parse_html(format!("<p style='margin:0;{style}'>").as_bytes(), None);
            let p = doc.descendants(doc.root()).find(|&n| doc.tag(n) == Some(lean_dom::atoms::P)).unwrap();
            let styles = compute_styles(&doc, &StyleContext::new(800.0, 600.0));
            let s = styles.get(p).unwrap();
            let got: Vec<_> = properties.split(' ').map(|n| computed_value(s, n, used, false).unwrap_or_default()).collect();
            assert_eq!(got.join(" | "), *want, "{style}: {properties}");
        }
    }

    const BOX: Used = Used { size: Some((50.0, 20.0)), padding: None, around: Some((400.0, 200.0)), place: None, flows: false };
    const ALL: &str = "top right bottom left";

    #[test]
    fn insets_out_of_the_flow() {
        for position in ["absolute", "fixed"] {
            let style = |rest: &str| format!("position:{position};{rest}");
            for (rest, want) in [
                ("top:1px;right:4px;bottom:3px;left:2px", "1px | 4px | 3px | 2px"),
                ("top:10%;right:75%;bottom:50%;left:25%", "20px | 300px | 100px | 100px"),
                ("top:calc(10% - 1px);right:75%;bottom:50%;left:25%", "19px | 300px | 100px | 100px"),
                // Too many: as computed.
                ("inset:100%;width:0;height:0", "200px | 400px | 200px | 400px"),
                // One side follows from the other.
                ("top:1px;left:2px", "1px | 348px | 179px | 2px"),
                ("bottom:3px;right:4px", "177px | 4px | 3px | 346px"),
                ("bottom:10%;right:10%", "160px | 40px | 20px | 310px"),
                ("top:-5px;left:500px", "-5px | -150px | 185px | 500px"),
                ("top:0;left:0;margin:5px 10% 7px auto", "0px | 310px | 168px | 0px"),
                // Only layout knows these.
                ("", "auto | auto | auto | auto"),
                ("top:0", "0px | auto | 180px | auto"),
                ("top:0;left:0;direction:rtl;writing-mode:vertical-rl", "0px | 350px | 180px | 0px"),
            ] {
                resolves(&[(style(rest).as_str(), ALL, want)], BOX);
            }
        }
    }

    #[test]
    fn margins_that_take_what_is_left() {
        let all = "margin-top margin-right margin-bottom margin-left";
        let cases = [
            ("margin:auto", all, "0px | 175px | 0px | 175px"),
            ("margin:1px 10% 2px auto", all, "1px | 40px | 2px | 310px"),
            ("margin-right:auto;margin-left:500px", all, "0px | 0px | 0px | 500px"),
        ];
        resolves(&cases, Used { flows: true, ..BOX });
        // In a flex container only layout knows.
        resolves(&[("margin:auto", all, "auto | auto | auto | auto")], BOX);
    }

    #[test]
    fn insets_of_the_place_in_the_flow() {
        let used = Used { place: Some((30.0, 40.0)), ..BOX };
        let cases = [
            ("position:absolute", ALL, "40px | 320px | 140px | 30px"),
            ("position:fixed;margin:1px 2px 3px 4px", ALL, "39px | 318px | 137px | 26px"),
            ("position:absolute;top:5px", ALL, "5px | 320px | 175px | 30px"),
            ("position:static", ALL, "auto | auto | auto | auto"),
        ];
        resolves(&cases, used);
    }

    #[test]
    fn insets_in_the_flow() {
        let cases = [
            ("position:relative", ALL, "0px | 0px | 0px | 0px"),
            ("position:relative;top:1px;left:2px", ALL, "1px | -2px | -1px | 2px"),
            ("position:relative;bottom:3px;right:4px", ALL, "-3px | 4px | 3px | -4px"),
            ("position:relative;top:1px;right:4px;bottom:3px;left:2px;direction:rtl", ALL, "1px | 4px | 3px | 2px"),
            ("position:relative;display:inline;left:75%", "left right", "300px | -300px"),
            // The height may depend on what is in it.
            ("position:relative;top:10%", "top bottom", "10% | auto"),
            ("position:sticky;top:1px;left:25%", ALL, "1px | auto | auto | 100px"),
            ("position:static;top:1px;left:25%", ALL, "1px | auto | auto | 25%"),
        ];
        resolves(&cases, BOX);
    }

    #[test]
    fn insets_without_a_box() {
        for position in ["absolute", "fixed", "relative", "sticky", "static"] {
            let style = format!("position:{position};top:1px;left:25%");
            resolves(&[(style.as_str(), ALL, "1px | auto | auto | 25%")], Used::default());
        }
    }

    #[test]
    fn insets_by_logical_names() {
        const NAMES: &str = "inset-block-start inset-block-end inset-inline-start inset-inline-end";
        let of = |rest: &str| format!("position:absolute;top:1px;left:2px;{rest}");
        for (rest, want) in [
            ("", "1px | 179px | 2px | 348px"),
            ("direction:rtl", "1px | 179px | 348px | 2px"),
            ("writing-mode:vertical-lr", "2px | 348px | 1px | 179px"),
            ("writing-mode:vertical-rl;direction:rtl", "348px | 2px | 179px | 1px"),
            ("writing-mode:sideways-lr", "2px | 348px | 179px | 1px"),
        ] {
            resolves(&[(of(rest).as_str(), NAMES, want)], BOX);
        }
        resolves(&[(of("").as_str(), "inset inset-block inset-inline", "1px 348px 179px 2px | 1px 179px | 2px 348px")], BOX);
        resolves(&[("position:relative", "inset inset-block", "0px | 0px")], BOX);
    }

    /// Layout is asked only where it has something to say.
    #[test]
    fn which_insets_need_a_layout() {
        for (style, property, want) in [
            ("position:absolute;top:1px", "top", false),
            ("position:absolute;top:1px", "bottom", true),
            ("position:absolute;top:1px", "left", true),
            ("position:absolute;left:1px", "left", false),
            ("position:absolute;top:1px", "inset", true),
            ("position:absolute;top:1%", "inset-block-start", true),
            ("position:relative", "top", true),
            ("position:relative;top:1%", "top", false),
            ("position:sticky;left:1%", "left", true),
            ("position:sticky", "left", false),
            ("top:1%", "top", false),
            ("position:relative;display:none", "top", false),
            ("position:absolute;left:1%;display:contents", "left", false),
        ] {
            let doc = lean_dom::parse_html(format!("<p style='{style}'>").as_bytes(), None);
            let p = doc.descendants(doc.root()).find(|&n| doc.tag(n) == Some(lean_dom::atoms::P)).unwrap();
            let styles = compute_styles(&doc, &StyleContext::new(800.0, 600.0));
            assert_eq!(is_sized(styles.get(p).unwrap(), property), want, "{style}: {property}");
        }
    }
}
