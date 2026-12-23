//! `::first-line` (CSS Pseudo-Elements 4 section 2.1).
//!
//! What is on the first line of a block has two styles, as its text may go on
//! below. The second one is in [`Tree::leads`], only for boxes that may be on
//! such a line. It is a guess in so far as an inline box with the same value
//! as the block around it is thought to have inherited it.

use std::collections::HashMap;
use std::rc::Rc;

use lean_style::ComputedStyle;

use crate::boxes::*;

/// A box with a style for its first line.
#[derive(Clone, Copy, Debug)]
pub struct Head {
    pub id: u32,
    /// The style of `::first-line`.
    pub line: u32,
}

/// The styles of a box on a first line.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Lead {
    pub style: u32,
    /// That of the innermost `::first-line`, with the background and the
    /// decoration.
    pub line: u32,
}

/// The block with the first line of `id`, which may be `id` itself.
fn first_lines(t: &Tree, id: u32) -> Option<u32> {
    let b = t.b(id);
    if b.has(INLINE_KIDS) {
        let ifc = t.ifcs.get(b.aux as usize)?;
        return (ifc.text_len > 0).then_some(id);
    }
    if !matches!(b.kind, Kind::Block | Kind::Cell) {
        return None;
    }
    for c in t.children(id).filter(|c| t.b(*c).in_flow()) {
        if t.b(c).kind != Kind::Block {
            return None;
        }
        let found = crate::engine::deep(|| first_lines(t, c));
        if found.is_some() {
            return found;
        }
    }
    None
}

/// Fills [`Tree::leads`] for new boxes.
pub fn find_leads(t: &mut Tree, styles: &mut Vec<Rc<ComputedStyle>>, heads: &[Head]) {
    // By block with lines: the style of the first one, and what it is
    // compared with.
    let mut found: Vec<(u32, u32, u32)> = Vec::new();
    for h in heads {
        let Some(id) = first_lines(t, h.id) else {
            continue;
        };
        let block = t.b(h.id).style;
        match found.iter_mut().find(|f| f.0 == id) {
            Some(f) => {
                let [outer, around, line] = [f.1, f.2, h.line].map(|i| &styles[i as usize]);
                let st = outer.on_first_line(around, line);
                (f.1, f.2) = (crate::build::push_style(styles, Rc::new(st)), block);
            }
            None => found.push((id, h.line, block)),
        }
    }
    for (id, line, block) in found {
        let mut known = HashMap::new();
        let mut of = |style: u32| {
            *known.entry(style).or_insert_with(|| {
                let [line, block, own] = [line, block, style].map(|i| &styles[i as usize]);
                let st = line.on_first_line(block, own);
                crate::build::push_style(styles, Rc::new(st))
            })
        };
        let mut stack = vec![id];
        while let Some(at) = stack.pop() {
            let b = *t.b(at);
            let style = of(b.style);
            t.leads.insert(at, Lead { style, line });
            if at == id || b.kind == Kind::Inline {
                let inside = |c: &u32| {
                    matches!(t.b(*c).kind, Kind::Inline | Kind::Text | Kind::Break)
                        && t.b(*c).in_flow()
                };
                stack.extend(t.children(at).filter(inside));
            }
        }
    }
}
