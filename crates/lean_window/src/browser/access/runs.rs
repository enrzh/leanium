//! AccessKit positions are local to a run. Keep the low 34 bits of the
//! owner's id, and put the run's first scalar above them.
use lean_ipc::access::{self, state, Touch};
use lean_sys::accesskit::{Action, Node, NodeId, Role, TextPosition, TextSelection};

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

pub(super) fn append(out: &mut Vec<(NodeId, Node)>, owner: u64, own: &access::Node, mut node: Node) {
    let field = own.is(state::TEXT)
        && matches!(
            own.role,
            access::Role::TextField | access::Role::SearchField | access::Role::TextArea | access::Role::EditableComboBox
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

        for c in rest.chars().take(255) {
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
            run.set_bounds(bounds);
        }
        if continued {
            if let Some(&prev) = runs.last() {
                run.set_previous_on_line(prev);
            }
        }
        continued = !part.ends_with('\n') && !next.is_empty();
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
    fn word_and_line_ranges_round_trip() {
        let field = access::Node {
            role: access::Role::TextArea,
            states: state::TEXT,
            value: "Öl 🌍 hi\nJa".into(),
            selection: Some([10, 3]),
            ..Default::default()
        };
        let mut out = vec![];
        append(&mut out, 8, &field, Node::new(Role::MultilineTextInput));
        assert_eq!(out[0].1.word_starts(), &[0, 5]);
        assert_eq!(out[0].1.character_lengths(), &[2, 1, 1, 4, 1, 1, 1, 1]);
        let range = out[2].1.text_selection().unwrap();
        assert_eq!(range.anchor.node, out[1].0);
        assert_eq!(select(8, range), Some(Touch::Select(10, 3)));
        assert_eq!(select(9, range), None);
    }
}
