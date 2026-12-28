//! AccessKit positions are local to a run. Keep the low 34 bits of the
//! owner's id, and put the run's first scalar above them.
use lean_ipc::access::{self, state, Touch};
use lean_sys::accesskit::{Action, Node, NodeId, Role, TextDirection, TextPosition, TextSelection};

const START: u64 = 1 << 34;
fn id(owner: u64, offset: usize) -> NodeId {
    NodeId(owner | ((offset as u64 + 1) * START))
}

pub(super) fn select(owner: u64, range: &TextSelection) -> Option<Touch> {
    let at = |p: TextPosition| {
        if p.node.0 % START != owner || p.character_index > 255 {
            return None;
        }
        let start = (p.node.0 / START).checked_sub(1)?;
        u32::try_from(start + p.character_index as u64).ok()
    };
    Some(Touch::Select(at(range.anchor)?, at(range.focus)?))
}

pub(super) fn append(
    out: &mut Vec<(NodeId, Node)>,
    owner: u64,
    own: &access::Node,
    mut node: Node,
    scale: f32,
) {
    let field = own.is(state::TEXT)
        && matches!(
            own.role,
            access::Role::TextField
                | access::Role::SearchField
                | access::Role::TextArea
                | access::Role::EditableComboBox
        );
    let text = if field { &own.value } else { &own.name };
    if (!field && own.role != access::Role::Text) || !node.children().is_empty() {
        out.push((NodeId(owner), node));
        return;
    }
    // A hostile value consisting entirely of newlines must not multiply
    // the number of nodes without bound.
    if text.bytes().filter(|b| *b == b'\n').take(257).count() > 256 || out.len() > 32000 {
        out.push((NodeId(owner), node));
        return;
    }
    let metrics = &own.metrics;
    let same_line = |i: usize| match (metrics.get(i.saturating_sub(1)), metrics.get(i)) {
        (Some(a), Some(b)) => a[2] == b[2] && a[3] == b[3],
        _ => true,
    };
    let mut runs = Vec::new();
    let mut first = 0;
    let mut rest = text.as_str();
    let mut continued = false;
    let mut word = false;
    let mut positions = [None, None];
    loop {
        let mut lengths = Vec::new();
        let mut words = Vec::new();
        let mut bytes = 0;

        let mut rtl = None;
        for c in rest.chars().take(255) {
            let at = first + lengths.len();
            if at > first && !same_line(at) {
                break;
            }
            if let Some(&[x, end, ..]) = metrics.get(at) {
                if x != end {
                    if rtl.is_some_and(|d| d != (x > end)) {
                        break;
                    }
                    rtl = Some(x > end);
                }
            }
            if c.is_alphanumeric() && !word {
                words.push(lengths.len() as u8);
            }
            word = c.is_alphanumeric();
            lengths.push(c.len_utf8() as u8);
            bytes += c.len_utf8();
            if c == '\n' {
                break;
            }
        }
        let (part, next) = rest.split_at(bytes);
        let last = first + lengths.len();
        let here = id(owner, first);
        let mut run = Node::new(Role::TextRun);
        run.set_value(part);
        run.set_character_lengths(lengths);
        run.set_word_starts(words);
        if let Some(bounds) = node.bounds() {
            if let Some(chars) = metrics.get(first..last).filter(|m| !m.is_empty()) {
                let rtl = rtl.unwrap_or(false);
                let left = chars
                    .iter()
                    .map(|m| m[0].min(m[1]))
                    .fold(f32::INFINITY, f32::min);
                let right = chars
                    .iter()
                    .map(|m| m[0].max(m[1]))
                    .fold(f32::NEG_INFINITY, f32::max);
                let top = bounds.y0 + f64::from(chars[0][2] * scale);
                run.set_bounds(lean_sys::accesskit::Rect {
                    x0: bounds.x0 + f64::from(left * scale),
                    x1: bounds.x0 + f64::from(right * scale),
                    y0: top,
                    y1: top + f64::from(chars[0][3] * scale),
                });
                run.set_text_direction(if rtl {
                    TextDirection::RightToLeft
                } else {
                    TextDirection::LeftToRight
                });
                run.set_character_positions(
                    chars
                        .iter()
                        .map(|m| (if rtl { right - m[0] } else { m[0] - left }) * scale)
                        .collect::<Vec<_>>(),
                );
                run.set_character_widths(
                    chars
                        .iter()
                        .map(|m| (m[1] - m[0]).abs() * scale)
                        .collect::<Vec<_>>(),
                );
            } else {
                run.set_bounds(bounds);
            }
        }
        if continued {
            if let Some(&prev) = runs.last() {
                run.set_previous_on_line(prev);
            }
        }
        continued = !part.ends_with('\n') && !next.is_empty() && same_line(last);
        if continued {
            run.set_next_on_line(id(owner, last));
        }
        runs.push(here);
        out.push((here, run));
        if let Some(selection) = own.selection {
            for (p, index) in positions.iter_mut().zip(selection) {
                let i = index as usize;
                if (first..=last).contains(&i) {
                    *p = Some(TextPosition {
                        node: here,
                        character_index: i - first,
                    });
                }
            }
        }
        if next.is_empty() && !part.ends_with('\n') {
            break;
        }
        first = last;
        rest = next;
    }
    node.set_children(runs);
    if !field {
        node.set_read_only();
    }
    if !own.is(state::DISABLED) {
        node.add_action(Action::SetTextSelection);
        if let [Some(anchor), Some(focus)] = positions {
            node.set_text_selection(TextSelection { anchor, focus });
        }
    }
    out.push((NodeId(owner), node));
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wrapped_rtl_geometry_is_relative_to_each_scaled_run() {
        let own = access::Node {
            role: access::Role::Text,
            name: "abאב".into(),
            metrics: vec![
                [1., 5., 0., 12.],
                [5., 11., 0., 12.],
                [10., 7., 12., 12.],
                [7., 2., 12., 12.],
            ],
            ..Default::default()
        };
        let mut node = Node::new(Role::Label);
        node.set_bounds(lean_sys::accesskit::Rect {
            x0: 10.,
            y0: 20.,
            x1: 40.,
            y1: 68.,
        });
        let mut out = vec![];
        append(&mut out, 8, &own, node, 2.);
        assert_eq!(out.len(), 3);
        assert!(out[0].1.next_on_line().is_none());
        assert_eq!(out[1].1.bounds().unwrap().y0, 44.);
        assert_eq!(out[1].1.text_direction(), Some(TextDirection::RightToLeft));
        assert_eq!(out[1].1.character_positions().unwrap(), &[0., 6.]);
        assert_eq!(out[1].1.character_widths().unwrap(), &[6., 10.]);
    }

    #[test]
    fn word_and_line_ranges_round_trip() {
        let field = access::Node {
            role: access::Role::TextArea,
            states: state::TEXT,
            value: "Öl 🌍 hi\nJa".into(),
            selection: Some([10, 3]),
            ..Default::default()
        };
        let mut out = vec![];
        append(
            &mut out,
            8,
            &field,
            Node::new(Role::MultilineTextInput),
            1.0,
        );
        assert_eq!(out[0].1.word_starts(), &[0, 5]);
        assert_eq!(out[0].1.character_lengths(), &[2, 1, 1, 4, 1, 1, 1, 1]);
        let range = out[2].1.text_selection().unwrap();
        assert_eq!(range.anchor.node, out[1].0);
        assert_eq!(select(8, range), Some(Touch::Select(10, 3)));
        assert_eq!(select(9, range), None);
    }
}
