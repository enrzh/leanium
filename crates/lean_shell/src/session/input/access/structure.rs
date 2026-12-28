//! Positions in the exposed tree, including sparse ARIA tables.
use super::*;

impl Maker<'_> {
    pub(super) fn describe(&mut self, id: NodeId, n: &mut Node) {
        n.related = [
            "aria-activedescendant",
            "aria-controls",
            "aria-details",
            "aria-errormessage",
            "aria-flowto",
        ]
        .map(|attr| {
            self.attr(id, attr)
                .and_then(|v| v.split_ascii_whitespace().next())
                .and_then(|key| self.by_id(key))
                .map_or(0, |target| target.index() as u32)
        });
        let number = |name| self.attr(id, name).and_then(|v| v.trim().parse::<u16>().ok()).unwrap_or(0);
        n.tokens = lean_ipc::access::TOKENS.map(|(name, values)| {
            self.attr(id, name)
                .and_then(|s| values.iter().position(|v| v.eq_ignore_ascii_case(s.trim())))
                .map_or(0, |i| i as u8 + 1)
        });
        n.set = [number("aria-posinset"), number("aria-setsize")];
        n.grid = match n.role {
            Role::Table | Role::Grid | Role::TreeGrid => [number("aria-rowcount"), number("aria-colcount"), 0, 0],
            Role::Row => [number("aria-rowindex"), number("aria-colindex"), 0, 0],
            Role::Cell | Role::GridCell | Role::RowHeader | Role::ColumnHeader => [
                number("aria-rowindex"),
                number("aria-colindex"),
                if matches!(self.tag(id), "td" | "th")
                    && self
                        .attr(id, "rowspan")
                        .is_some_and(|v| v.trim().parse::<u16>() == Ok(0))
                {
                    0
                } else {
                    number("rowspan").max(number("aria-rowspan")).max(1)
                },
                number("colspan").max(number("aria-colspan")).max(1),
            ],
            _ => [0; 4],
        };
    }
}

#[derive(Default)]
struct Table {
    group: Option<u32>,
    remaining: u16,
    row: u16,
    column: u16,
    // Last occupied row of each column with a spanning cell.
    occupied: HashMap<u16, u16>,
}

pub(super) fn tables(nodes: &mut [Node]) {
    let mut rows = HashMap::<u32, u16>::new();
    for row in nodes.iter().filter(|n| n.role == Role::Row) {
        *rows.entry(row.parent).or_default() += 1;
    }
    let mut owners = Vec::new();
    let mut tables = HashMap::<usize, Table>::new();
    let mut budget = MAX_NODES * 16;
    for i in 0..nodes.len() {
        let (before, after) = nodes.split_at_mut(i);
        let n = &mut after[0];
        let owner = if matches!(n.role, Role::Table | Role::Grid | Role::TreeGrid) {
            Some(i)
        } else {
            owners.get(n.parent as usize).copied().flatten()
        };
        owners.push(owner);
        let Some(index) = owner else { continue };
        let Some(root) = before.get_mut(index) else { continue };
        let t = tables.entry(index).or_default();
        match n.role {
            Role::Row => {
                if t.group != Some(n.parent) {
                    t.group = Some(n.parent);
                    t.occupied.clear();
                }
                if let Some(left) = rows.get_mut(&n.parent) {
                    t.remaining = *left;
                    *left = left.saturating_sub(1);
                }
                if n.grid[0] == 0 {
                    n.grid[0] = t.row.saturating_add(1);
                }
                t.row = n.grid[0];
                t.column = n.grid[1].max(1);
                root.grid[0] = root.grid[0].max(t.row);
            }
            Role::Cell | Role::GridCell | Role::ColumnHeader | Role::RowHeader if t.row > 0 => {
                if n.grid[0] == 0 {
                    n.grid[0] = t.row;
                }
                if n.grid[1] == 0 {
                    while budget > 0 && t.column < u16::MAX && t.occupied.get(&t.column).is_some_and(|r| *r >= t.row) {
                        t.column += 1;
                        budget -= 1;
                    }
                    n.grid[1] = t.column;
                }
                if n.grid[2] == 0 {
                    n.grid[2] = t.remaining.max(1);
                }
                let [r, c, h, w] = n.grid;
                let last = c.saturating_add(w.saturating_sub(1));
                t.column = last.saturating_add(1);
                root.grid[1] = root.grid[1].max(last);
                if h > 1 {
                    for col in (c..=last).take(budget) {
                        t.occupied.insert(col, r.saturating_add(h - 1));
                        budget -= 1;
                    }
                }
            }
            _ => {}
        }
    }
}

// The static label has collapsed whitespace. Map its boundaries back
// to the document without exposing or selecting hidden leading text.
pub(super) fn offsets(raw: &str, label: &str) -> Option<Vec<usize>> {
    let mut result = Vec::new();
    let mut expected = label.chars();
    for word in raw.split_whitespace() {
        let start = word.as_ptr() as usize - raw.as_ptr() as usize;
        if !result.is_empty() {
            if expected.next()? != ' ' {
                return None;
            }
        }
        for (i, c) in word.char_indices() {
            result.push(start + i);
            if expected.next()? != c {
                return None;
            }
        }
        result.push(start + word.len());
    }
    expected.next().is_none().then_some(result)
}

impl PageSession<'_> {
    pub(super) fn select_label(&mut self, number: u32, a: u32, b: u32) -> bool {
        let Some(n) = self
            .input
            .reading
            .as_ref()
            .and_then(|r| r.told.as_ref())
            .and_then(|t| t.nodes.iter().find(|n| n.id == number && n.role == Role::Text))
        else {
            return false;
        };
        let Some(node) = NodeId::from_index(number as usize) else {
            return true;
        };
        let Some(ends) = self.engine.doc(|d| offsets(d.text(node)?, &n.name)) else {
            return true;
        };
        let (Some(&from), Some(&to)) = (ends.get(a as usize), ends.get(b as usize)) else {
            return true;
        };
        let host = self.host_of(node).map(|h| h.node);
        self.set_focus(host);
        let at = |offset| lean_layout::TextPosition { node, offset };
        if self.engine.doc(|d| {
            d.is_alive(node) && connected(d, node) && d.text(node).is_some_and(|s| s.is_char_boundary(from) && s.is_char_boundary(to))
        }) {
            self.input.selection = Some(Selection {
                from: at(from),
                to: at(to),
            });
            self.input.selecting_page = false;
            self.tell_host_selection();
        }
        true
    }

    pub(super) fn label_selection(&self, tree: &mut Tree, doc: &Document) {
        let Some(s) = self.input.selection.filter(|s| s.from.node == s.to.node) else {
            return;
        };
        let Some(n) = tree
            .nodes
            .iter_mut()
            .find(|n| n.role == Role::Text && n.id as usize == s.from.node.index())
        else {
            return;
        };
        let Some(ends) = doc.text(s.from.node).and_then(|raw| offsets(raw, &n.name)) else {
            return;
        };
        if let (Ok(a), Ok(b)) = (ends.binary_search(&s.from.offset), ends.binary_search(&s.to.offset)) {
            n.selection = Some([a as u32, b as u32]);
        }
    }
}

impl Maker<'_> {
    /// Append owned items in IDREF order. Ignore the ownership changes as
    /// a group if they would make a cycle or exceed the tree's depth limit.
    pub(super) fn ownership(&mut self, nodes: &mut Vec<Node>) {
        let mut edges = Vec::new();
        for (i, n) in nodes.iter().enumerate().skip(1) {
            let Some(id) = NodeId::from_index(n.id as usize) else { continue };
            let Some(ids) = self.attr(id, "aria-owns") else { continue };
            if is_whole(n.role) {
                continue;
            }
            for token in ids.split_ascii_whitespace().take(64) {
                if let Some(target) = self.by_id(token) {
                    edges.push((i, target.index() as u32));
                }
                if edges.len() >= MAX_NODES {
                    return;
                }
            }
        }
        if edges.is_empty() {
            return;
        }
        let index: HashMap<_, _> = nodes.iter().enumerate().map(|(i, n)| (n.id, i)).collect();
        let mut moved = vec![false; nodes.len()];
        let mut children = vec![Vec::new(); nodes.len()];
        for (parent, target) in edges {
            let Some(&child) = index.get(&target) else { continue };
            if child == 0 || child == parent || moved[child] || nodes[child].parent as usize == parent {
                continue;
            }
            moved[child] = true;
            children[parent].push(child);
        }
        for list in &mut children {
            list.reverse();
        }
        for (i, n) in nodes.iter().enumerate().skip(1).rev() {
            if !moved[i] {
                children[n.parent as usize].push(i);
            }
        }
        let mut order = Vec::with_capacity(nodes.len());
        let mut stack = vec![(0usize, 0u32, 1)];
        while let Some((i, parent, depth)) = stack.pop() {
            if depth > MAX_LEVELS {
                return;
            }
            let here = order.len() as u32;
            order.push((i, parent));
            stack.extend(children[i].iter().map(|&child| (child, here, depth + 1)));
        }
        if order.len() != nodes.len() {
            return;
        }
        *nodes = order
            .into_iter()
            .map(|(i, parent)| {
                let mut n = std::mem::take(&mut nodes[i]);
                n.parent = parent;
                n
            })
            .collect();
    }
}

pub(super) fn sets(nodes: &mut [Node]) {
    // AccessKit expects the size on the container, ARIA on each item.
    let mut sizes = vec![0; nodes.len()];
    for n in nodes.iter().skip(1) {
        let size = &mut sizes[n.parent as usize];
        *size = (*size).max(n.set[0]).max(n.set[1]);
    }
    for (n, size) in nodes.iter_mut().zip(sizes) {
        n.set[1] = size;
    }
}
