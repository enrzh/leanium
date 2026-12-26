//! All canvases of a page, within a memory budget.

use super::{CanvasCommand, CanvasResources, CanvasSurface};
use crate::geometry::DeviceRect;
use crate::images::{ImageId, ImageStore};
use std::collections::HashMap;

/// What the canvases of a [`CanvasStore`] take.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct CanvasMemory {
    /// Canvases, with or without pixels.
    pub canvases: usize,
    /// Bytes of pixels, compressed ones included.
    pub bytes: usize,
}

struct Slot {
    surface: CanvasSurface,
    image: ImageId,
    hidden: bool,
    recreatable: bool,
    lost: bool,
    used: u64,
}

/// Canvases by number, shown as images of an [`ImageStore`].
///
/// Above the budget, the pixels of hidden canvases that have not been used the
/// longest are compressed, or dropped if the page can draw them again. Drawing
/// that would need more than the limit is ignored.
pub struct CanvasStore {
    slots: HashMap<u32, Slot>,
    budget: usize,
    limit: usize,
    clock: u64,
}

impl Default for CanvasStore {
    /// 128 MB before hidden canvases shrink, 512 MB at most.
    fn default() -> Self {
        Self::new(128 << 20, 512 << 20)
    }
}

impl CanvasStore {
    /// Creates a store with a budget and a limit in bytes.
    pub fn new(budget: usize, limit: usize) -> Self {
        Self {
            slots: HashMap::new(),
            budget,
            limit: limit.max(budget),
            clock: 0,
        }
    }

    /// Adds a transparent canvas and returns the image that stands for it.
    /// One with the same number is closed first.
    pub fn open(&mut self, id: u32, width: u32, height: u32, images: &ImageStore) -> ImageId {
        self.close(id, images);
        let surface = CanvasSurface::new(width, height);
        let image = surface.show(images);
        let slot = Slot {
            surface,
            image,
            hidden: false,
            recreatable: false,
            lost: false,
            used: self.clock,
        };
        self.slots.insert(id, slot);
        image
    }

    /// Forgets a canvas and its image.
    pub fn close(&mut self, id: u32, images: &ImageStore) {
        if let Some(slot) = self.slots.remove(&id) {
            images.remove(slot.image);
        }
    }

    /// Forgets all canvases, as when the page goes away.
    pub fn clear(&mut self, images: &ImageStore) {
        for (_, slot) in self.slots.drain() {
            images.remove(slot.image);
        }
    }

    /// The image of a canvas, for display lists, for
    /// [`CanvasCommand::Image`] and for patterns.
    pub fn image(&self, id: u32) -> Option<ImageId> {
        self.slots.get(&id).map(|s| s.image)
    }

    /// Runs commands on a canvas. Returns false if there is none, or if there
    /// was no memory for its pixels.
    pub fn draw(
        &mut self,
        id: u32,
        commands: &[CanvasCommand],
        resources: &CanvasResources,
    ) -> bool {
        let sizes = commands.iter().filter_map(|c| match c {
            CanvasCommand::Reset { width, height } => Some(*width as usize * *height as usize * 4),
            _ => None,
        });
        let most = sizes.max().unwrap_or(0);
        self.with(id, most, |s| s.replay(commands, resources))
            .is_some_and(|r| r.1)
    }

    /// See [`CanvasSurface::read`].
    pub fn read(&mut self, id: u32, area: [u32; 4]) -> Option<Vec<u8>> {
        self.with(id, 0, |s| s.read(area))?.0
    }

    /// See [`CanvasSurface::write`]. Returns false like [`draw`](Self::draw).
    pub fn write(&mut self, id: u32, area: [u32; 4], pixels: &[u8]) -> bool {
        self.with(id, 0, |s| s.write(area, pixels))
            .is_some_and(|r| r.1)
    }

    /// See [`CanvasSurface::replace`]. Returns false like [`draw`](Self::draw).
    pub fn replace(&mut self, id: u32, area: [u32; 4], pixels: &[u8], ready: bool) -> bool {
        self.with(id, 0, |s| s.replace(area, pixels, ready))
            .is_some_and(|r| r.1)
    }

    /// See [`CanvasSurface::fill`]. Returns false like [`draw`](Self::draw).
    pub fn fill(&mut self, id: u32, area: [u32; 4], ready: bool, row: impl FnMut(usize, &mut [u8]) -> bool) -> bool {
        self.with(id, 0, |s| s.fill(area, ready, row)).is_some_and(|r| r.1)
    }

    /// See [`CanvasSurface::encode`].
    pub fn encode(
        &mut self,
        id: u32,
        kind: &str,
        quality: Option<f64>,
    ) -> Option<(&'static str, Vec<u8>)> {
        self.with(id, 0, |s| s.encode(kind, quality))?.0
    }

    /// See [`CanvasSurface::decode`].
    pub fn decode(&mut self, id: u32, file: &[u8], max_pixels: usize) -> Option<(u32, u32)> {
        let most = max_pixels.min(self.limit.saturating_sub(self.memory().bytes) / 4);
        self.with(id, 0, |s| s.decode(file, most))?.0
    }

    /// Runs `f` on a canvas and tells whether it could take memory. `most` is
    /// what it may need beyond its size now.
    fn with<R>(
        &mut self,
        id: u32,
        most: usize,
        f: impl FnOnce(&mut CanvasSurface) -> R,
    ) -> Option<(R, bool)> {
        self.clock += 1;
        let slot = self.slots.get_mut(&id)?;
        slot.used = self.clock;
        let (held, full) = (slot.surface.bytes(), slot.surface.full_bytes().max(most));
        // Only a canvas that gets pixels, or gets them back, can be too much.
        let fits = held >= full || {
            self.trim(self.budget.saturating_sub(full - held), Some(id));
            self.memory().bytes + (full - held) <= self.limit
        };
        let slot = self.slots.get_mut(&id)?;
        slot.surface.may_grow = fits;
        let result = f(&mut slot.surface);
        Some((result, fits))
    }

    /// Tells whether a canvas is out of sight: not in the document, not
    /// displayed, or on a page in the background.
    pub fn set_hidden(&mut self, id: u32, hidden: bool) {
        if let Some(s) = self.slots.get_mut(&id) {
            s.hidden = hidden;
        }
    }

    /// Tells whether the pixels may be dropped while the canvas is hidden,
    /// because the page listens for `contextlost` and draws again.
    pub fn set_recreatable(&mut self, id: u32, recreatable: bool) {
        if let Some(s) = self.slots.get_mut(&id) {
            s.recreatable = recreatable;
        }
    }

    /// Whether the pixels of a canvas were dropped since the last call.
    pub fn take_lost(&mut self, id: u32) -> bool {
        let slot = self.slots.get_mut(&id);
        slot.is_some_and(|s| std::mem::take(&mut s.lost))
    }

    /// The image and the changed part of each canvas that was drawn on since
    /// the last call.
    pub fn take_damage(&mut self) -> Vec<(ImageId, DeviceRect)> {
        let slots = self.slots.values_mut();
        slots
            .filter_map(|s| Some((s.image, s.surface.take_damage()?)))
            .collect()
    }

    /// Compresses or drops pixels of hidden canvases until at most `keep`
    /// bytes remain, if possible. Returns the bytes freed.
    pub fn trim_hidden(&mut self, keep: usize) -> usize {
        self.trim(keep, None)
    }

    fn trim(&mut self, keep: usize, except: Option<u32>) -> usize {
        let before = self.memory().bytes;
        if before <= keep {
            return 0;
        }
        let mut hidden: Vec<(bool, u64, u32)> = self
            .slots
            .iter()
            .filter(|(id, s)| s.hidden && Some(**id) != except && s.surface.bytes() > 0)
            .map(|(id, s)| (!s.recreatable, s.used, *id))
            .collect();
        // First those that can be dropped, then the oldest.
        hidden.sort_unstable();
        let mut freed = 0;
        for (keeps, _, id) in hidden {
            if before - freed <= keep {
                break;
            }
            let Some(s) = self.slots.get_mut(&id) else {
                continue;
            };
            freed += match keeps {
                true => s.surface.compress(),
                false => {
                    s.lost = true;
                    s.surface.discard()
                }
            };
        }
        freed
    }

    /// Bytes held now.
    pub fn memory(&self) -> CanvasMemory {
        CanvasMemory {
            canvases: self.slots.len(),
            bytes: self.slots.values().map(|s| s.surface.bytes()).sum(),
        }
    }
}
