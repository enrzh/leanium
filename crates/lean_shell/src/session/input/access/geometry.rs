//! Reuse field caret stops and batch static text ranges into one layout walk.
use super::*;
use lean_ipc::access::MAX_METRICS;
use lean_layout::{LayoutResult, TextPosition};
use lean_paint::FontContext;

impl PageSession<'_> {
    pub(super) fn run_geometry(
        &self,
        tree: &mut Tree,
        doc: &Document,
        layout: &LayoutResult,
        fonts: &FontContext,
        boxes: &HashMap<u32, Rect>,
    ) {
        let mut left = MAX_METRICS;
        // A field lookup searches the box tree. Give the focused field first choice.
        let mut fields = 32;
        let focus = tree.focus;
        for focused in [true, false] {
            for n in tree
                .nodes
                .iter_mut()
                .filter(|n| n.is(state::TEXT) && (focus == Some(n.id)) == focused)
            {
                if fields == 0 {
                    break;
                }
                let Some(id) = NodeId::from_index(n.id as usize) else {
                    continue;
                };
                let Some(kind) = forms::text_kind(doc, id) else {
                    continue;
                };
                let count = n.value.chars().count();
                if count == 0
                    || count > left
                    || kind == TextKind::Password
                    || doc.holds_password(id)
                {
                    continue;
                }
                fields -= 1;
                let [x, y, w, h] = n.area;
                if let Some((stops, _)) =
                    self.field_stops(id, kind, &n.value, Rect::new(x, y, w, h), true)
                {
                    n.metrics = stops
                        .iter()
                        .take(count)
                        .map(|s| [s.x - x, s.end - x, s.top - y, s.height])
                        .collect();
                    left -= n.metrics.len();
                }
            }
        }
        let mut pieces = Vec::new();
        let mut labels = Vec::new();
        for (i, n) in tree
            .nodes
            .iter()
            .enumerate()
            .filter(|(_, n)| n.role == Role::Text)
        {
            let Some(node) = NodeId::from_index(n.id as usize) else {
                continue;
            };
            let Some(rect) = boxes.get(&n.id) else {
                continue;
            };
            let Some(ends) = doc
                .text(node)
                .and_then(|raw| structure::offsets(raw, &n.name))
            else {
                continue;
            };
            let count = ends.len().saturating_sub(1);
            if count == 0 || count > left {
                continue;
            }
            left -= count;
            let at = |offset| TextPosition { node, offset };
            pieces.extend(ends.windows(2).map(|p| (at(p[0]), at(p[1]))));
            labels.push((i, rect, count));
        }
        if pieces.is_empty() {
            return;
        }
        let mut rects = layout.character_rects(doc, fonts, &pieces).into_iter();
        for (i, origin, count) in labels {
            let mut last = [0., 0., 0., origin.height];
            for parts in rects.by_ref().take(count) {
                if let Some((r, rtl)) = parts.first() {
                    let (x, end) = (r.x - origin.x, r.right() - origin.x);
                    last = if *rtl {
                        [end, x, r.y - origin.y, r.height]
                    } else {
                        [x, end, r.y - origin.y, r.height]
                    };
                } else {
                    // A collapsed space at a wrap has no fragment.
                    last[0] = last[1];
                }
                tree.nodes[i].metrics.push(last);
            }
        }
    }
}
