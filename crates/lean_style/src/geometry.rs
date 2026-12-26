//! The properties of SVG that say where a shape is. This crate does not
//! interpret them. They count as custom properties with a name from here, which
//! are registered: lengths are computed, transitions go between them, and
//! nothing is inherited. `width` and `height` are those of boxes.

use std::rc::Rc;

use crate::declarations::Wide;
use crate::parse::{Blanks, Cx};
use crate::typed::{self, Syntax};
use crate::vars::{has_substitution, Registered};

const PREFIX: &str = "--lean-svg-";

/// The names in style sheets, and those of the custom properties that hold the
/// values: `px`, a percentage or `calc()` of both; for `d`, `path()` as written.
pub const SVG_GEOMETRY: [(&str, &str); 8] = [
    ("cx", "--lean-svg-cx"),
    ("cy", "--lean-svg-cy"),
    ("r", "--lean-svg-r"),
    ("rx", "--lean-svg-rx"),
    ("ry", "--lean-svg-ry"),
    ("x", "--lean-svg-x"),
    ("y", "--lean-svg-y"),
    ("d", "--lean-svg-d"),
];

thread_local! {
    static RULES: Vec<Registered> = SVG_GEOMETRY
        .iter()
        .filter_map(|(name, custom)| {
            let syntax = Syntax::parse(match *name {
                "d" => "*",
                "rx" | "ry" => "auto | <length-percentage>",
                _ => "<length-percentage>",
            })?;
            Registered::new(Rc::from(*custom), syntax, false, None)
        })
        .collect();
}

pub(crate) fn rules() -> Vec<Registered> {
    RULES.with(Clone::clone)
}

/// The custom property for one of SVG.
pub(crate) fn key(name: &str) -> Option<&'static str> {
    if name.len() > 2 {
        return None;
    }
    let mut all = SVG_GEOMETRY.iter();
    all.find(|p| p.0.eq_ignore_ascii_case(name)).map(|p| p.1)
}

pub(crate) fn is_key(custom: &str) -> bool {
    custom.starts_with(PREFIX)
}

/// The property of SVG that a custom one stands for.
pub(crate) fn name(custom: &str) -> Option<&'static str> {
    let name = custom.strip_prefix(PREFIX)?;
    SVG_GEOMETRY.iter().find(|p| p.0 == name).map(|p| p.0)
}

/// Whether a declaration of the property `key` is valid.
pub(crate) fn fits(key: &str, text: &str) -> bool {
    let text = text.css_trim();
    if text.is_empty() {
        return false;
    }
    if has_substitution(text) || Wide::from_keyword(text).is_some() {
        return true;
    }
    RULES.with(|rules| {
        let Some(rule) = rules.iter().find(|r| r.name() == key) else {
            return false;
        };
        if rule.syntax.is_any() {
            return text == "none" || text.starts_with("path(") && text.ends_with(')');
        }
        let (env, style) = Default::default();
        typed::compute(&rule.syntax, text, &Cx::probe(&env, &style)).is_some()
    })
}
