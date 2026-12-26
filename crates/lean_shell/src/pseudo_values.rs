//! `getComputedStyle` for pseudo-elements. The property is written like
//! `::before color`.

use lean_dom::NodeId;
use lean_style::{ComputedStyle, Display, ListStylePosition, StyleMap};

use crate::computed::{computed_value, is_sized, Used};

/// The name of the pseudo-element, without colons, and the property.
pub(crate) fn split(property: &str) -> Option<(&str, &str)> {
    property.strip_prefix("::")?.split_once(' ')
}

/// Whether the value depends on the box of a `::before` or `::after`.
pub(crate) fn wants_box(which: &str, style: &ComputedStyle, name: &str) -> bool {
    matches!(which, "before" | "after") && is_sized(style, name)
}

/// The value of a property of a pseudo-element; `style` is what the rules make
/// of it, if any applies. `used` is about its box.
pub(crate) fn value(
    styles: &StyleMap,
    node: NodeId,
    (which, name): (&str, &str),
    style: Option<&ComputedStyle>,
    used: Used,
    moves: bool,
) -> Option<String> {
    let own = styles.get(node)?;
    if which == "marker" && name == "display" {
        let is_inside = own.text.list_style_position == ListStylePosition::Inside;
        return Some(if is_inside { "inline" } else { "block" }.into());
    }
    if let Some(s) = style.filter(|_| counts(which, name)) {
        return computed_value(s, name, used, moves);
    }
    if name == "content" && matches!(which, "before" | "after") {
        return Some("none".into());
    }
    // There is none, or that does not apply to it, but it would inherit.
    let is_item = matches!(which, "before" | "after")
        && matches!(own.layout.display, Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid);
    let plain = own.anonymous_child(if is_item { Display::Block } else { Display::Inline });
    computed_value(&plain, name, Used::default(), moves)
}

/// Whether a property applies to a pseudo-element, by css-pseudo-4. The others
/// are as if nobody had set them.
fn counts(which: &str, name: &str) -> bool {
    let within = |all: &[&str]| all.iter().any(|p| name.strip_prefix(p).is_some_and(|rest| rest.is_empty() || rest.starts_with('-')));
    if name.starts_with("--") {
        return true;
    }
    const COLORS: &[&str] = &["color", "background-color", "text-decoration", "text-shadow", "text-emphasis-color", "-webkit-text-fill-color", "-webkit-text-stroke", "text-underline"];
    const LINE: &[&str] = &[
        "font", "color", "background", "word-spacing", "letter-spacing", "text-decoration", "text-underline", "text-transform",
        "text-shadow", "text-emphasis", "text-justify", "text-box", "-webkit-text-fill-color", "-webkit-text-stroke", "line-height", "vertical-align",
        "baseline-shift", "alignment-baseline", "baseline-source", "dominant-baseline", "opacity", "animation", "ruby-position",
    ];
    const LETTER: &[&str] = &["margin", "padding", "border", "box-shadow", "float", "display", "initial-letter", "shape"];
    const MARKER: &[&str] = &[
        "font", "color", "white-space", "text-wrap-mode", "text-combine-upright", "unicode-bidi", "direction", "content", "quotes", "animation", "transition", "cursor",
        "line-height", "hyphens", "letter-spacing", "line-break", "overflow-wrap", "word-wrap", "tab-size", "text-transform", "word-break", "word-spacing",
        "text-decoration-skip-ink", "text-emphasis", "text-shadow",
    ];
    match which {
        "first-line" => within(LINE),
        "first-letter" => within(LINE) || within(LETTER),
        "marker" => within(MARKER),
        "placeholder" => !matches!(name, "writing-mode" | "direction" | "text-orientation"),
        "selection" | "target-text" | "grammar-error" | "spelling-error" => within(COLORS),
        _ => true,
    }
}
