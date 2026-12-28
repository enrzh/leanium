//! Preserve enumerated ARIA states and one-based web indices.
use lean_ipc::access::{state, Node as Source, Role};
use lean_sys::accesskit::{
    AriaCurrent, AutoComplete, HasPopup, Invalid, Node, Orientation, SortDirection, VerticalOffset,
};

pub(super) fn apply(n: &mut Node, own: &Source) {
    match own.role {
        Role::Subscript => n.set_vertical_offset(VerticalOffset::Subscript),
        Role::Superscript => n.set_vertical_offset(VerticalOffset::Superscript),
        _ => {}
    }
    let [current, popup, invalid, sort, axis, complete] = own.tokens;
    if own.is(state::CURRENT) {
        n.set_aria_current(match current {
            1 => AriaCurrent::Page,
            2 => AriaCurrent::Step,
            3 => AriaCurrent::Location,
            4 => AriaCurrent::Date,
            5 => AriaCurrent::Time,
            _ => AriaCurrent::True,
        });
    }
    if own.is(state::POPUP) {
        n.set_has_popup(match popup {
            1 => HasPopup::Listbox,
            2 => HasPopup::Tree,
            3 => HasPopup::Grid,
            4 => HasPopup::Dialog,
            _ => HasPopup::Menu,
        });
    }
    if own.is(state::INVALID) {
        n.set_invalid(match invalid {
            1 => Invalid::Grammar,
            2 => Invalid::Spelling,
            _ => Invalid::True,
        });
    }
    if sort > 0 {
        n.set_sort_direction(match sort {
            1 => SortDirection::Ascending,
            2 => SortDirection::Descending,
            _ => SortDirection::Other,
        });
    }
    if axis > 0 {
        n.set_orientation(if axis == 1 {
            Orientation::Horizontal
        } else {
            Orientation::Vertical
        });
    }
    if complete > 0 {
        n.set_auto_complete(match complete {
            1 => AutoComplete::Inline,
            2 => AutoComplete::List,
            _ => AutoComplete::Both,
        });
    }
    if own.is(state::ATOMIC) {
        n.set_live_atomic();
    }
    let [r, c, h, w] = own.grid.map(usize::from);
    if matches!(own.role, Role::Table | Role::Grid | Role::TreeGrid) {
        n.set_row_count(r);
        n.set_column_count(c);
    } else {
        if r > 0 {
            n.set_row_index(r - 1);
        }
        if c > 0 {
            n.set_column_index(c - 1);
        }
        if h > 0 {
            n.set_row_span(h);
        }
        if w > 0 {
            n.set_column_span(w);
        }
    }
    let [pos, count] = own.set.map(usize::from);
    if pos > 0 {
        n.set_position_in_set(pos - 1);
    }
    if count > 0 {
        n.set_size_of_set(count);
    }
}

// AppKit's adapter announces a changed label. For atomic regions give
// it one label, suppressing the individual announcements below it.
pub(super) fn atomic(nodes: &[Source]) -> Vec<Option<String>> {
    let mut labels = vec![None; nodes.len()];
    let mut leaf = vec![true; nodes.len()];
    for n in nodes.iter().skip(1) {
        if let Some(parent) = leaf.get_mut(n.parent as usize) {
            *parent = false;
        }
    }
    let mut owners: Vec<Option<usize>> = Vec::with_capacity(nodes.len());
    for (i, n) in nodes.iter().enumerate() {
        let mut owner = owners.get(n.parent as usize).copied().flatten();
        if n.live != lean_ipc::access::Live::Off || n.is(state::SILENT) || n.is(state::BUSY) {
            owner = None;
            if n.live != lean_ipc::access::Live::Off && n.is(state::ATOMIC) && !n.is(state::BUSY) {
                owner = Some(i);
                labels[i] = Some(n.name.clone());
            }
        } else if let Some(parent) = owner {
            if let Some(text) = &mut labels[parent] {
                if leaf[i] && !n.name.is_empty() && text.len() < 8192 {
                    if !text.is_empty() {
                        text.push(' ');
                    }
                    text.push_str(
                        &n.name[..n
                            .name
                            .floor_char_boundary(8192usize.saturating_sub(text.len()))],
                    );
                }
            }
        }
        owners.push(owner);
    }
    labels
}

pub(super) fn relations(
    n: &mut Node,
    own: &Source,
    base: u64,
    ids: &std::collections::HashSet<u32>,
) {
    let [active, controls, details, error, flow] = own.related.map(|id| {
        (id != 0 && id != own.id && ids.contains(&id))
            .then_some(lean_sys::accesskit::NodeId(base | u64::from(id)))
    });
    if let Some(id) = active {
        n.set_active_descendant(id);
    }
    if let Some(id) = controls {
        n.push_controlled(id);
    }
    if let Some(id) = details {
        n.push_detail(id);
    }
    if let Some(id) = error.filter(|_| own.is(state::INVALID)) {
        n.set_error_message(id);
    }
    if let Some(id) = flow {
        n.push_flow_to(id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lean_sys::accesskit::{NodeId, Role as SystemRole};

    #[test]
    fn only_references_in_this_page_and_one_atomic_announcement() {
        let mut nodes = vec![
            Source {
                id: 1,
                live: lean_ipc::access::Live::Polite,
                states: state::ATOMIC,
                related: [2, 99, 0, 0, 0],
                ..Default::default()
            },
            Source {
                id: 2,
                role: Role::Text,
                name: "Guten".into(),
                ..Default::default()
            },
            Source {
                id: 3,
                role: Role::Text,
                name: "Tag".into(),
                ..Default::default()
            },
        ];
        let mut item = Node::new(SystemRole::Group);
        relations(
            &mut item,
            &nodes[0],
            1 << 32,
            &[1, 2, 3].into_iter().collect(),
        );
        assert_eq!(item.active_descendant(), Some(NodeId((1 << 32) | 2)));
        assert!(item.controls().is_empty());
        assert_eq!(atomic(&nodes)[0].as_deref(), Some("Guten Tag"));
        nodes[2].role = Role::Button;
        nodes[2].name = "Fertig".into();
        assert_eq!(atomic(&nodes)[0].as_deref(), Some("Guten Fertig"));
        nodes[0].states |= state::BUSY;
        assert!(atomic(&nodes)[0].is_none());
    }
}
