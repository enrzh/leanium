//! Record named stacking contexts separately in the same walk as the root.
use crate::{
    finish::page_transform,
    paint::{self, Painter},
    LayoutResult, View,
};
use lean_paint::{Affine, BlendMode, DisplayList, FontContext, ImageId, Rect, Sampling};
use lean_style::ComputedStyle;
use std::rc::Rc;

/// One part of the view, in viewport coordinates.
pub struct Snapshot {
    /// Author name, per-element name for match-element, or empty for an unnamed canvas.
    pub name: Rc<str>,
    /// Border bounds after transforms.
    pub rect: Rect,
    /// Commands with other named descendants removed.
    pub list: DisplayList,
}

/// One sampled image pseudo-element.
pub struct TransitionImage {
    /// Captured pixels.
    pub image: ImageId,
    /// Animated bounds.
    pub rect: Rect,
    /// Transforms around the animated box.
    pub matrix: Affine,
    /// Effective opacity.
    pub opacity: f32,
    /// Add to the previous image in the same isolated pair.
    pub add: bool,
    /// Start an isolated pair.
    pub pair: bool,
}

impl LayoutResult {
    /// Returns None for duplicate names or too many simultaneous captures.
    pub fn snapshots(&self, fonts: &FontContext, viewport: Rect) -> Option<Vec<Snapshot>> {
        let root = self.tree.boxes.get(self.root.0 as usize)?;
        let name = self
            .styles
            .get(root.style as usize)?
            .extra()
            .view_transition_name
            .clone();
        if name.as_ref().is_some_and(|n| n.len() > 256) {
            return None;
        }
        let mut names = std::collections::HashSet::new();
        names.extend(name.iter().cloned());
        for layer in self.tree.layers.iter() {
            if layer.id == self.root.0 {
                continue;
            }
            let b = self.tree.b(layer.id);
            if let Some(n) = self
                .styles
                .get(b.style as usize)?
                .extra()
                .view_transition_name
                .as_ref()
            {
                if n.len() > 256 || !names.insert(unique(n, b.node)) || names.len() > 16 {
                    return None;
                }
            }
        }
        let mut p = paint::painter(self, fonts, &View::of(viewport), None);
        p.captures = Some(Vec::new());
        p.draw();
        let mut parts = p.captures.take()?;
        // A root that opted out still paints beneath the animated groups.
        if name.is_some() || !parts.is_empty() {
            parts.insert(
                0,
                Snapshot {
                    name: name.unwrap_or_default(),
                    rect: p.port,
                    list: p.list,
                },
            );
        }
        Some(parts)
    }

    /// Show sampled images in place of ordinary paint for this recording.
    pub fn set_transition(&mut self, images: Option<Rc<[TransitionImage]>>) {
        self.transition = images;
    }
}

fn unique(name: &Rc<str>, node: u32) -> Rc<str> {
    if name.as_ref() == "match-element" {
        format!("-lean-match-{node}").into()
    } else {
        name.clone()
    }
}

impl TransitionImage {
    /// Transform of a pseudo-element about its own transform origin.
    pub fn transform(style: &ComputedStyle, rect: Rect) -> Affine {
        page_transform(style, rect)
    }
}

impl Painter<'_> {
    pub(crate) fn begin_capture(&mut self, id: u32, rect: Rect) -> Option<usize> {
        if self.captures.is_none() || id == self.r.root.0 {
            return None;
        }
        let st = self.st(id);
        let name = unique(st.extra().view_transition_name.as_ref()?, self.t.b(id).node);
        let rect = page_transform(st, rect).map_rect(&rect);
        let parts = self.captures.as_mut()?;
        let i = parts.len();
        if i >= 16 {
            return None;
        }
        parts.push(Snapshot {
            name,
            rect,
            list: std::mem::take(&mut self.list),
        });
        Some(i)
    }

    pub(crate) fn paint_transition(&mut self) {
        let Some(parts) = &self.r.transition else {
            return;
        };
        self.list
            .push_transform(Affine::translate(self.port.x, self.port.y));
        for part in parts.iter() {
            if part.pair {
                self.list.push_blend(BlendMode::Normal);
            }
            if part.add {
                self.list.push_blend(BlendMode::PlusLighter);
            }
            self.list.push_opacity(part.opacity);
            self.list.push_transform(part.matrix);
            self.list
                .image(part.image, part.rect, None, Sampling::Smooth);
            self.list.pop_transform();
            self.list.pop_layer();
            if part.add {
                self.list.pop_layer();
                self.list.pop_layer();
            }
        }
        self.list.pop_transform();
    }
}
