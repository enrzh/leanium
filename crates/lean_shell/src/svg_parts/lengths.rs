//! Lengths of drawings: those of attributes, and those of style sheets, which
//! win over them.

use lean_dom::{Document, NodeId};
use lean_style::{StyleMap, SVG_GEOMETRY};

use super::{is_svg, outermost, Parts};

/// A length in px: a number, one with a unit, a percentage of `whole`, or a sum
/// of these in `calc()`, as `lean_style` writes it.
pub(crate) fn length(text: &str, whole: f32, em: f32) -> Option<f32> {
    let one = |v: &str| {
        let end = v.trim_end_matches(|c: char| c.is_ascii_alphabetic() || c == '%').len();
        let (number, unit) = v.split_at(end);
        let unit = match &*unit.to_ascii_lowercase() {
            "" | "px" => 1.0,
            "%" => whole / 100.0,
            "em" => em,
            "ex" | "ch" => em / 2.0,
            // SEAM: the size of the root is not looked up.
            "rem" | "pc" => 16.0,
            "pt" => 4.0 / 3.0,
            "in" => 96.0,
            "cm" => 96.0 / 2.54,
            "mm" => 96.0 / 25.4,
            _ => return None,
        };
        number.parse::<f32>().ok().map(|n| n * unit).filter(|n| n.is_finite())
    };
    let text = text.trim();
    let Some(inside) = text.strip_prefix("calc(").and_then(|v| v.strip_suffix(')')) else { return one(text) };
    let (mut sum, mut sign) = (0.0, 1.0);
    for word in inside.split_ascii_whitespace() {
        match word {
            "+" => sign = 1.0,
            "-" => sign = -1.0,
            v => sum += sign * one(v)?,
        }
    }
    Some(sum).filter(|n: &f32| n.is_finite())
}

/// What the percentages of a geometry property refer to.
pub(crate) fn whole(name: &str, (w, h): (f32, f32)) -> f32 {
    match name {
        "r" => ((w * w + h * h) / 2.0).sqrt(),
        "y" | "cy" | "ry" | "height" => h,
        _ => w,
    }
}

fn applies(tag: &str, name: &str) -> bool {
    match name {
        "cx" | "cy" => matches!(tag, "circle" | "ellipse"),
        "r" => tag == "circle",
        "rx" | "ry" => matches!(tag, "rect" | "ellipse"),
        "x" | "y" | "width" | "height" => matches!(tag, "svg" | "rect" | "image" | "use" | "foreignObject"),
        "d" => tag == "path",
        _ => false,
    }
}

/// What style sheets say about a geometry property of an element, written as
/// for its attribute, which counts if this is `None`. It can be `auto` or
/// `calc()`.
pub(crate) fn geometry(doc: &Document, styles: &StyleMap, node: NodeId, name: &str) -> Option<String> {
    if !is_svg(doc, node) || !applies(doc.tag_name(node)?, name) {
        return None;
    }
    let style = styles.get(node)?;
    let known = SVG_GEOMETRY.iter().find(|p| p.0 == name);
    let value = match known {
        Some((_, custom)) => style.custom_property(custom)?.trim().to_owned(),
        None => lean_style::property_value(style, name)?,
    };
    if name == "d" {
        if value == "none" {
            return Some(String::new());
        }
        let path = value.strip_prefix("path(")?.strip_suffix(')')?.trim();
        let quote = path.chars().next().filter(|c| matches!(c, '\'' | '"'))?;
        return Some(path.strip_prefix(quote)?.strip_suffix(quote)?.to_owned());
    }
    if value == "auto" {
        // Of the sizes, the attribute has the say then.
        return matches!(name, "rx" | "ry").then_some(value);
    }
    let negative = value.starts_with('-') && !matches!(name, "x" | "y" | "cx" | "cy");
    (!negative && length(&value, 1.0, 1.0).is_some()).then_some(value)
}

/// The computed value of a geometry property. `None` if it is another one, or
/// one that layout knows.
pub(super) fn geometry_value(doc: &Document, styles: &StyleMap, node: NodeId, name: &str) -> Option<String> {
    let is_size = matches!(name, "width" | "height");
    if !is_size && !SVG_GEOMETRY.iter().any(|p| p.0 == name) {
        return None;
    }
    let usual = match name {
        "width" | "height" | "rx" | "ry" => "auto",
        "d" => "none",
        _ => "0px",
    };
    let own = is_svg(doc, node) && doc.tag_name(node).is_some_and(|tag| applies(tag, name));
    if !own || doc.tag_name(node) == Some("svg") && outermost(doc, node).is_none() {
        return (!is_size).then(|| usual.to_owned());
    }
    let sheet = geometry(doc, styles, node, name);
    let value = sheet.as_deref().or_else(|| doc.attr_by_name(node, name)).unwrap_or("").trim();
    if name == "d" && !value.is_empty() {
        return Some(format!("path(\"{value}\")"));
    }
    if value.ends_with('%') || value.starts_with("calc(") {
        return Some(value.to_owned());
    }
    let em = styles.get(node).map_or(16.0, |s| s.text.font_size);
    Some(length(value, 0.0, em).map_or_else(|| usual.to_owned(), |v| format!("{v}px")))
}

impl Parts<'_> {
    pub(super) fn length(&self, node: NodeId, name: &str, whole: f32) -> Option<f32> {
        let sheet = geometry(self.doc, self.styles, node, name);
        let text = sheet.as_deref().or_else(|| self.doc.attr_by_name(node, name))?;
        length(text, whole, self.styles.get(node).map_or(16.0, |s| s.text.font_size))
    }

    /// The data of a path.
    pub(super) fn data(&self, node: NodeId) -> String {
        let sheet = geometry(self.doc, self.styles, node, "d");
        sheet.unwrap_or_else(|| self.doc.attr_by_name(node, "d").unwrap_or("").to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::length;

    #[test]
    fn lengths_have_units() {
        for (text, want) in [
            ("5", Some(5.0)),
            (" -.5px ", Some(-0.5)),
            ("50%", Some(100.0)),
            ("0.5em", Some(5.0)),
            ("3pt", Some(4.0)),
            ("calc(50% - 10px)", Some(90.0)),
            ("calc(10px + 1em)", Some(20.0)),
            ("auto", None),
            ("", None),
            ("inf", None),
            ("1e39", None),
            ("5 6", None),
        ] {
            assert_eq!(length(text, 200.0, 10.0), want, "{text}");
        }
    }
}
