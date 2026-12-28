//! Selection.modify uses the same text stops as editing keys.
use super::{host_of, keeps_space, selected, Boundary, Shared};
use lean_dom::{EditStep, StaticRange};

pub(super) fn modify(shared: &Shared, action: &str, direction: &str, unit: &str) -> bool {
    let extend = match action {
        "move" => false,
        "extend" => true,
        _ => return false,
    };
    let back = match direction {
        "backward" | "left" => true,
        "forward" | "right" => false,
        _ => return false,
    };
    let step = match unit {
        "character" | "line" => EditStep::Char,
        "word" => EditStep::Word,
        "lineboundary" | "paragraphboundary" => EditStep::Line,
        "documentboundary" => EditStep::All,
        _ => return false,
    };
    let (host, design) = {
        let state = shared.state.borrow();
        let Some((_, focus)) = selected(&state.doc) else {
            return false;
        };
        match host_of(&state, focus.node) {
            Some(host) => (host.node, state.editing.design),
            None => {
                let Some(host) = lean_dom::editing_host(&state.doc, focus.node, true) else {
                    return false;
                };
                (host.node, true)
            }
        }
    };
    let keeps = keeps_space(shared, host);
    let state = &mut *shared.state.borrow_mut();
    let Some((anchor, focus)) = selected(&state.doc) else {
        return false;
    };
    let to = if !extend && anchor != focus && unit == "character" {
        let Some(order) = state.doc.compare_boundaries(anchor, focus) else {
            return false;
        };
        if order.is_lt() == back {
            anchor
        } else {
            focus
        }
    } else {
        let view = state.view();
        let next = |at, step| lean_dom::step(view.document, at, step, back, design, keeps);
        let Some(mut to) = next(focus, step) else {
            return false;
        };
        if matches!(unit, "line" | "lineboundary") {
            let rect = |at| {
                let range = StaticRange { start: at, end: at };
                shared
                    .host
                    .borrow_mut()
                    .range_rects(&view, &range)?
                    .first()
                    .copied()
            };
            if let Some(place) =
                visual_line(focus, unit == "line", |p| next(p, EditStep::Char), rect)
            {
                to = place;
            } else if unit == "line" {
                // Without layout, cross the next hard break.
                if let Some(end) = next(focus, EditStep::Line) {
                    to = next(end, EditStep::Char).unwrap_or(end);
                }
            }
        }
        to
    };
    let from = if extend { anchor } else { to };
    (anchor, focus) != (from, to) && state.select_points(Some((from, to)))
}

/// Stop at the edge, or take the closest column of the adjacent visual line.
fn visual_line(
    mut at: Boundary,
    across: bool,
    next: impl Fn(Boundary) -> Option<Boundary>,
    mut rect: impl FnMut(Boundary) -> Option<[f64; 4]>,
) -> Option<Boundary> {
    let [x, y, _, height] = rect(at)?;
    let mut best = at;
    let mut other = None;
    let mut distance = f64::INFINITY;
    // Each probe may involve shaping. Never scan an entire long document.
    for _ in 0..256 {
        let Some(p) = next(at).filter(|p| *p != at) else {
            break;
        };
        at = p;
        let Some([left, top, _, h]) = rect(at) else {
            continue;
        };
        let center = top + h / 2.0;
        if center >= y && center < y + height {
            best = at;
        } else if !across || other.is_some_and(|(a, b)| center < a || center >= b) {
            break;
        } else {
            other = Some((top, top + h));
            if (left - x).abs() < distance {
                distance = (left - x).abs();
                best = at;
            }
        }
    }
    Some(best)
}

#[test]
fn wrapped_lines_keep_the_column() {
    let doc = lean_dom::parse_html(b"<p>", None);
    let point = |offset| Boundary::new(doc.root(), offset);
    let next = |at: Boundary| Some(point(at.offset + 1));
    let rect = |at: Boundary| Some([(at.offset % 5) as f64, (at.offset / 5) as f64, 0.0, 1.0]);
    assert_eq!(visual_line(point(2), true, next, rect), Some(point(7)));
    assert_eq!(visual_line(point(2), false, next, rect), Some(point(4)));
}
