//! Lists inside of lists, for documents in frames.

use crate::display_list::{Command, DisplayList};
use crate::geometry::{Affine, Point, Rect};
use crate::images::ImageId;
use crate::shared::RasterAssets;
use std::fmt;
use std::sync::Arc;

/// Lists deeper than this are not painted.
pub(crate) const MAX_NESTED: usize = 8;

/// A list drawn by another one. The list is shared, not copied.
#[derive(Clone)]
pub struct NestedList {
    /// What is drawn.
    pub list: Arc<DisplayList>,
    /// The fonts and images of that list, whose ids mean nothing to the outer
    /// one.
    pub assets: RasterAssets,
    /// The part of the outer list it shows in.
    pub clip: Rect,
    /// Where the origin of the list is in the outer one.
    pub origin: Point,
}

impl fmt::Debug for NestedList {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NestedList")
            .field("list", &self.list)
            .field("clip", &self.clip)
            .field("origin", &self.origin)
            .finish_non_exhaustive()
    }
}

impl NestedList {
    pub(crate) fn same_place(&self, other: &Self) -> bool {
        (self.clip, self.origin) == (other.clip, other.origin)
    }

    /// An area of the list as the outer one sees it.
    fn seen(&self, area: &Rect) -> Option<Rect> {
        let c = &self.clip;
        let r = Rect::from_edges(
            (area.x + self.origin.x).max(c.x),
            (area.y + self.origin.y).max(c.y),
            (area.right() + self.origin.x).min(c.right()),
            (area.bottom() + self.origin.y).min(c.bottom()),
        );
        (!r.is_empty()).then_some(r)
    }

    /// Where two lists in the same place differ, seen from outside.
    pub(crate) fn changed_area(&self, other: &Self) -> Option<Rect> {
        if !self.assets.agrees(&other.assets) {
            return Some(self.clip);
        }
        if Arc::ptr_eq(&self.list, &other.list) {
            return None;
        }
        self.seen(&self.list.changed_area(&other.list)?)
    }
}

/// The smallest rectangle around both.
pub(crate) fn around(a: Option<Rect>, b: Rect) -> Rect {
    a.map_or(b, |a| {
        Rect::from_edges(
            a.x.min(b.x),
            a.y.min(b.y),
            a.right().max(b.right()),
            a.bottom().max(b.bottom()),
        )
    })
}

impl DisplayList {
    /// Draws another list inside of `nested.clip`. It keeps its own fonts and
    /// images, and only a reference to it is stored, so a frame that scrolls
    /// or changes costs its page no more than this.
    ///
    /// The result has the pixels that the commands of that list would give
    /// between a clip and a translation. For rounded corners, push another
    /// clip around it. Lists nested more than eight deep are not painted.
    pub fn nested_list(&mut self, nested: NestedList) {
        let clip = nested.clip;
        let i = self.add_nested(nested);
        self.stream_mut().plain(Command::List(i));
        self.stream_mut().drew(&clip, true);
    }

    /// Puts a list in the place of an image: wherever this list draws
    /// `image`, it draws `list` instead, clipped to the box of the image.
    /// `scroll` is the point of `list` that goes to the top left corner.
    /// Returns whether the image was found.
    ///
    /// Layout records the content of a frame as an image, at the right depth
    /// among everything else; this turns it into the document itself. The
    /// image can be of one transparent pixel, as only its box matters.
    pub fn replace_image(
        &mut self,
        image: ImageId,
        list: &Arc<DisplayList>,
        assets: &RasterAssets,
        scroll: Point,
    ) -> bool {
        if !self.images().iter().any(|d| d.image == image) {
            return false;
        }
        let mut found = Vec::new();
        let mut commands = self.packed();
        let mut place = commands.place();
        while let Some(command) = commands.next() {
            if let Command::Image(n) = command {
                let draw = self.images().get(n as usize);
                if let Some(d) = draw.filter(|d| d.image == image) {
                    found.push((place, d.dest));
                }
            }
            place = commands.place();
        }
        for (place, clip) in &found {
            let i = self.add_nested(NestedList {
                list: list.clone(),
                assets: assets.clone(),
                clip: *clip,
                origin: Point::new(clip.x - scroll.x, clip.y - scroll.y),
            });
            self.stream_mut().image_to_list(*place, i);
        }
        !found.is_empty()
    }

    /// Where a part of a nested list shows in this one, at any depth. `None`
    /// if it does not. For what changes without a change of the list, such as
    /// a canvas in a frame; [`changed_area`](Self::changed_area) looks into
    /// nested lists itself.
    pub fn nested_area(&self, list: &Arc<DisplayList>, part: Rect) -> Option<Rect> {
        self.area_in(list, part, 0)
    }

    fn area_in(&self, list: &Arc<DisplayList>, part: Rect, depth: usize) -> Option<Rect> {
        if self.nested_lists().is_empty() || depth >= MAX_NESTED {
            return None;
        }
        let mut ts = Affine::IDENTITY;
        let mut stack = Vec::new();
        let mut area = None;
        for command in self.packed() {
            self.follow(&command, &mut ts, &mut stack);
            let Command::List(n) = command else { continue };
            let Some(n) = self.nested_lists().get(n as usize) else {
                continue;
            };
            let inner = match Arc::ptr_eq(&n.list, list) {
                true => Some(part),
                false => n.list.area_in(list, part, depth + 1),
            };
            if let Some(r) = inner.and_then(|r| n.seen(&r)) {
                area = Some(around(area, ts.map_rect(&r)));
            }
        }
        let reach = self.filter_reach();
        area.map(|a| if reach > 0.0 { a.inflate(reach) } else { a })
    }
}
