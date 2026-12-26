//! Text positions are measured in user units. DOM indices count UTF-16 units.
use super::*;

struct Cell {
    owner: NodeId,
    x: f32,
    y: f32,
    width: f32,
    ascent: f32,
    descent: f32,
    selected: bool,
}

#[derive(Default)]
pub(super) struct Labels {
    cells: Vec<Cell>,
    x: f32,
    y: f32,
    chunk: usize,
    anchor: f32,
    space: bool,
}

impl Labels {
    fn align(&mut self) {
        let Some(first) = self.cells.get(self.chunk) else { return };
        let shift = self.anchor * (self.x - first.x);
        for c in self.cells.iter_mut().skip(self.chunk) {
            c.x -= shift;
        }
        self.chunk = self.cells.len();
    }

    pub(super) fn hit(&self, x: f32, y: f32) -> Option<NodeId> {
        self.cells.iter().rev().find(|c| x >= c.x && x < c.x+c.width && y >= c.y-c.ascent && y < c.y+c.descent).map(|c| c.owner)
    }

    pub(super) fn bounds(&self) -> Rect {
        self.cells.iter().map(|c| Rect::new(c.x, c.y-c.ascent, c.width, c.ascent+c.descent))
            .reduce(|a,b| union(&a,&b)).unwrap_or_default()
    }

    pub(super) fn answer(&self, args: &str) -> Option<String> {
        let mut words = args.split_ascii_whitespace();
        let kind = words.next()?;
        let mut index = || words.next()?.parse::<usize>().ok();
        Some(match kind {
            "count" => self.cells.len().to_string(),
            "start" => {
                let c = self.cells.get(index()?)?;
                format!("{} {}",c.x,c.y)
            }
            "length" => self.cells.iter().skip(index()?).take(index()?).map(|c| c.width).sum::<f32>().to_string(),
            _ => return None,
        })
    }

    fn append(&mut self, p: &mut Parts<'_>, node: NodeId, selected: bool, input: &str) -> Option<()> {
        let style = p.styles.get(node)?;
        let mut size = style.text.font_size;
        for n in std::iter::once(node).chain(p.doc.ancestors(node)).take(MAX_DEPTH) {
            if let Some(v) = p.length(n, "font-size", size) {
                size = v;
                break;
            }
        }
        let mut text = String::new();
        p.left = p.left.checked_sub(input.len().div_ceil(4))?;
        for c in input.chars() {
            if c.is_ascii_whitespace() {
                self.space = !self.cells.is_empty() || !text.is_empty();
            } else {
                if self.space { text.push(' '); }
                self.space = false;
                text.push(c);
            }
        }
        if text.is_empty() { return Some(()); }
        let request = lean_layout::font_request(&style.text);
        let runs = p.fonts?.shape(&text, &request, size);
        let mut widths = vec![None; text.len()];
        let (mut ascent, mut descent) = (0.0f32, 0.0f32);
        for run in runs {
            ascent = ascent.max(run.ascent);
            descent = descent.max(run.descent);
            for g in run.glyphs {
                let slot = widths.get_mut(g.cluster as usize)?;
                *slot.get_or_insert(0.0) += g.x_advance;
            }
        }
        let fallback = ascent + descent == 0.0;
        if fallback { (ascent,descent) = (size*0.8,size*0.2); }
        let mut chars = text.char_indices().peekable();
        while let Some((i,c)) = chars.next() {
            let mut units = c.len_utf16();
            while !fallback && chars.peek().is_some_and(|(j,_)| widths.get(*j) == Some(&None)) {
                units += chars.next()?.1.len_utf16();
            }
            let width = widths.get(i)?.unwrap_or(size*0.6) / units as f32;
            for _ in 0..units {
                self.cells.push(Cell { owner:node, x:self.x,y:self.y,width,ascent,descent,selected });
                self.x += width;
            }
        }
        Some(())
    }

    fn visit(&mut self, p: &mut Parts<'_>, node: NodeId, target: NodeId, selected: bool, depth: usize) -> Option<()> {
        if depth > MAX_DEPTH { return None; }
        let doc = p.doc;
        let selected = selected || node == target;
        if depth == 0 || doc.attr_by_name(node,"x").is_some() || doc.attr_by_name(node,"y").is_some() {
            self.align();
            self.x = p.length(node,"x",p.around.0).unwrap_or(self.x);
            self.y = p.length(node,"y",p.around.1).unwrap_or(self.y);
            self.anchor = match paint_text(doc,p.styles,node,"text-anchor").as_deref() {
                Some("end") => 1.0,
                Some("middle") => 0.5,
                _ => 0.0,
            };
        }
        self.x += p.across(node,"dx");
        self.y += p.down(node,"dy");
        for child in doc.children(node) {
            p.left = p.left.checked_sub(1)?;
            if doc.is_text(child) {
                self.append(p,node,selected,doc.text(child)?)?;
            } else if matches!(doc.tag_name(child),Some("tspan" | "a" | "textPath"))
                && !p.styles.get(child).is_some_and(|s| s.layout.display == Display::None) {
                self.visit(p,child,target,selected,depth+1)?;
            }
        }
        Some(())
    }
}

impl Parts<'_> {
    pub(super) fn text(&mut self, node: NodeId) -> Option<Labels> {
        self.fonts?;
        let root = std::iter::once(node).chain(self.doc.ancestors(node)).take(MAX_DEPTH)
            .find(|n| self.doc.tag_name(*n) == Some("text"))?;
        let mut labels = Labels::default();
        labels.visit(self,root,node,false,0)?;
        labels.align();
        labels.cells.retain(|c| c.selected);
        Some(labels)
    }

    pub(super) fn instance(&mut self, node: NodeId, depth: usize) -> Option<Rect> {
        let doc = self.doc;
        let id = doc.attr_by_name(node,"href").or_else(||doc.attr_ns(node,Namespace::XLink,doc.peek_atom("href")?))?.strip_prefix('#')?;
        let ids = self.ids.get_or_insert_with(|| {
            let mut ids = std::collections::HashMap::new();
            for n in doc.descendants(doc.containing_shadow_root(node).unwrap_or(doc.root())).take(MAX_PARTS) {
                if let Some(key) = doc.id(n) { ids.entry(doc.atom_str(key)).or_insert(n); }
            }
            ids
        });
        let target = *ids.get(id)?;
        if self.refs.contains(&target) { return None; }
        let mut m = Affine::translate(self.across(node,"x"),self.down(node,"y"));
        let around = self.around;
        if matches!(doc.tag_name(target),Some("symbol" | "svg")) {
            let size = |name, whole| self.length(node,name,whole).or_else(|| self.length(target,name,whole)).unwrap_or(whole);
            let size = (size("width",around.0),size("height",around.1));
            m = m.concat(&view(doc,target,size));
            self.around = view_box(doc,target).map_or(size,|v| (v[2],v[3]));
        } else {
            m = m.concat(&self.placed(target));
        }
        self.refs.push(target);
        let r = self.own(target,depth+1);
        self.refs.pop();
        self.around = around;
        r.map(|r| m.map_rect(&r))
    }
}
