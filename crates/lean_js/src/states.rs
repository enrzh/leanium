//! Pseudo-classes that ask for more than an attribute of the element: language,
//! direction, headings, slots. They answer as those of the style engine do
//! (`lean_style/src/selector.rs`); neither crate can use the other.

use lean_dom::{atoms, Document, NodeId};

/// `:lang()`: whether the language of the element is in one of the ranges.
pub(crate) fn has_language(doc: &Document, el: NodeId, ranges: &[String]) -> bool {
    let mut around = std::iter::successors(Some(el), |&n| parent_or_host(doc, n));
    let lang = around.find_map(|n| doc.attr(n, atoms::LANG)).unwrap_or("");
    ranges.iter().any(|r| in_range(lang, r))
}

/// `:has-slotted`
pub(crate) fn has_slotted(doc: &Document, el: NodeId) -> bool {
    doc.is_slot(el)
        && !doc.assigned_nodes(el).is_empty()
        && !doc.flattened_assigned_nodes(el).is_empty()
}

/// `:open`
pub(crate) fn is_open(doc: &Document, el: NodeId) -> bool {
    doc.is_html_element(el)
        && matches!(doc.tag(el), Some(atoms::DETAILS | atoms::DIALOG))
        && doc.attr(el, atoms::OPEN).is_some()
}

/// Whether a language is in a range, by the extended filtering of RFC 4647.
fn in_range(lang: &str, range: &str) -> bool {
    if lang.is_empty() || range.is_empty() {
        return lang.is_empty() && range.is_empty();
    }
    let (mut tags, mut wanted) = (lang.split('-'), range.split('-'));
    let first = |r: &str, t: &str| r == "*" || r.eq_ignore_ascii_case(t);
    if !first(wanted.next().unwrap_or(""), tags.next().unwrap_or("")) {
        return false;
    }
    wanted.filter(|w| *w != "*").all(|w| loop {
        match tags.next() {
            Some(t) if t.eq_ignore_ascii_case(w) => return true,
            Some(t) if t.len() != 1 => {}
            _ => return false,
        }
    })
}

/// The parent, or the host of the tree. Slots do not count.
fn parent_or_host(doc: &Document, id: NodeId) -> Option<NodeId> {
    let up = doc.parent(id)?;
    match doc.is_shadow_root(up) {
        true => doc.shadow_host(up),
        false => Some(up),
    }
}

/// The level of an HTML heading, with the offsets of what it is in.
pub(crate) fn heading_level(doc: &Document, id: NodeId) -> Option<i32> {
    let own = match doc.tag(id)? {
        atoms::H1 => 1,
        atoms::H2 => 2,
        atoms::H3 => 3,
        atoms::H4 => 4,
        atoms::H5 => 5,
        atoms::H6 => 6,
        _ => return None,
    };
    if !doc.is_html_element(id) {
        return None;
    }
    let (mut offset, mut at) = (0, Some(id));
    while let Some(n) = at.filter(|n| doc.is_element(*n) && offset < 8) {
        let own = doc.attr_by_name(n, "headingoffset");
        let own = own.and_then(|v| v.trim_ascii().parse::<i32>().ok());
        offset += own.unwrap_or(0).clamp(0, 8);
        if doc.attr_by_name(n, "headingreset").is_some() {
            break;
        }
        at = parent_or_host(doc, n);
    }
    Some((own + offset).min(9))
}

/// What `dir` says, if it is one of the known values: true for `auto`.
fn dir_auto(doc: &Document, id: NodeId) -> Option<Result<bool, ()>> {
    let v = doc.attr(id, atoms::DIR)?;
    match () {
        _ if v.eq_ignore_ascii_case("rtl") => Some(Ok(true)),
        _ if v.eq_ignore_ascii_case("ltr") => Some(Ok(false)),
        _ if v.eq_ignore_ascii_case("auto") => Some(Err(())),
        _ => None,
    }
}

/// Whether the direction of an element follows its text.
fn has_auto_direction(doc: &Document, id: NodeId) -> bool {
    match dir_auto(doc, id) {
        Some(v) => v.is_err(),
        None => doc.tag(id) == Some(atoms::BDI) && doc.is_html_element(id),
    }
}

/// The directionality of an element (HTML section 3.2.6.4).
pub(crate) fn is_rtl(doc: &Document, id: NodeId) -> bool {
    let mut at = Some(id);
    while let Some(n) = at.filter(|n| doc.is_element(*n)) {
        match dir_auto(doc, n) {
            Some(Ok(rtl)) => return rtl,
            _ if has_auto_direction(doc, n) => return text_is_rtl(doc, n),
            _ => {}
        }
        let kind = || doc.attr(n, atoms::TYPE);
        if doc.tag(n) == Some(atoms::INPUT) && kind().is_some_and(|t| t.eq_ignore_ascii_case("tel"))
        {
            return false;
        }
        at = parent_or_host(doc, n);
    }
    false
}

/// The direction of the first letter that has one.
fn text_is_rtl(doc: &Document, id: NodeId) -> bool {
    let first = |text: &str| text.chars().find_map(letter_is_rtl);
    if doc.tag(id) == Some(atoms::INPUT) {
        return doc.current_value(id).and_then(first) == Some(true);
    }
    // What is typed into a <textarea>. Until then its text counts.
    if let Some(typed) = doc.typed_value(id) {
        return first(typed) == Some(true);
    }
    let mut at = doc.first_child(id);
    while let Some(n) = at {
        let skip = match doc.is_element(n) {
            true => {
                matches!(
                    doc.tag(n),
                    Some(atoms::BDI | atoms::SCRIPT | atoms::STYLE | atoms::TEXTAREA)
                ) || dir_auto(doc, n).is_some()
            }
            false => {
                if let Some(rtl) = doc.text(n).and_then(first) {
                    return rtl;
                }
                true
            }
        };
        at = match doc.first_child(n).filter(|_| !skip) {
            Some(c) => Some(c),
            None => {
                let up = std::iter::successors(Some(n), |n| doc.parent(*n));
                up.take_while(|n| *n != id)
                    .find_map(|n| doc.next_sibling(n))
            }
        };
    }
    false
}

/// Whether a letter is of a script from right to left; nothing for characters
/// that have no direction.
fn letter_is_rtl(c: char) -> Option<bool> {
    match u32::from(c) {
        0x5BE..=0x8FF
        | 0xFB1D..=0xFDFF
        | 0xFE70..=0xFEFC
        | 0x10800..=0x10FFF
        | 0x1E800..=0x1EFFF => c.is_alphabetic().then_some(true),
        0x200E => Some(false),
        0x200F => Some(true),
        _ => c.is_alphabetic().then_some(false),
    }
}
