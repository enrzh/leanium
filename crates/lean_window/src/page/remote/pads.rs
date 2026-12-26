//! What does not scroll with a page in a process of its own: boxes that are fixed, and
//! those that stick to the window, which moves them without asking the page. Also elements
//! that are moved or faded by an animation, of which the page only says where they are. The page
//! process says with each layout where they are (`lean_ipc::pad`); here their pictures
//! become the layers of the [`Scene`] that a page in this process has. One with the same
//! look as before is not asked for again.

use std::collections::HashMap;

use lean_ipc::pad::{Pad, Shift};
use lean_layout::StickAxis;
use lean_paint::{Affine, ImageId};

use super::picture::Picture;
use super::*;
use crate::scene::MovingLayer;
use crate::tiles::PxRect;

/// The picture of one, by its look.
struct Kept {
    size: (u32, u32),
    /// As the page has painted it, if far frames are seen through it.
    raw: Option<Picture>,
    /// `None` if nothing is to be seen.
    picture: Option<ImageId>,
    /// For one that moves: the same address for the same look, so the window keeps its
    /// picture of it.
    band: Option<Arc<Band>>,
}

#[derive(Default)]
pub(super) struct Pads {
    all: Vec<Pad>,
    kept: HashMap<u32, Kept>,
}

impl Pads {
    /// Drops all of it.
    pub(super) fn clear(&mut self, images: &ImageStore) {
        self.all = Vec::new();
        for picture in std::mem::take(&mut self.kept).into_values().filter_map(|k| k.picture) {
            images.remove(picture);
        }
    }

    /// See [`Picture::rest`].
    pub(super) fn rest(&mut self, now: Instant) -> Option<Instant> {
        self.kept.values_mut().filter_map(|k| k.raw.as_mut()?.rest(now)).min()
    }
}

/// The corner of its picture is the origin of its list.
fn placed([a, b, c, d, e, f]: [f32; 6], (x, y): (f32, f32)) -> Affine {
    Affine::new(a, b, c, d, e, f).concat(&Affine::translate(x, y))
}

impl Remote<'_> {
    /// Moves those that the page moves. Returns whether any of them is there.
    pub(super) fn shift(&mut self, all: &[Shift]) -> bool {
        let scale = self.scene.geometry().scale;
        let mut any = false;
        for s in all {
            let Some(pad) = self.pads.all.iter_mut().find(|p| p.moves.as_ref().is_some_and(|m| m.id == s.id && m.stick.is_none())) else { continue };
            let corner = (pad.at.0 as f32 / scale, pad.at.1 as f32 / scale);
            any |= self.scene.move_layer(s.id, placed(s.matrix, corner), s.opacity);
            if let Some(m) = &mut pad.moves {
                // For the next time that they are laid.
                (m.matrix, m.opacity) = (s.matrix, s.opacity);
            }
        }
        any
    }

    /// Gets the pictures that are missing and puts all into the scene. How many and how
    /// large they are was checked when they were read.
    pub(super) fn show_pads(&mut self, scene: &Scene, pads: &[Pad]) -> Result<(), String> {
        let is_of = |look: &u32, kept: &Kept| pads.iter().any(|p| p.look == *look && p.size == kept.size);
        let images = &self.images;
        self.pads.kept.retain(|look, kept| {
            let stays = is_of(look, kept);
            if let Some(picture) = kept.picture.filter(|_| !stays) {
                images.remove(picture);
            }
            stays
        });
        self.pads.all = pads.to_vec();
        for (index, pad) in (0..).zip(pads) {
            if self.pads.kept.contains_key(&pad.look) {
                continue;
            }
            let mut kept = Kept { size: pad.size, raw: None, picture: None, band: None };
            if let Some(rgba) = self.process.pad(index, pad.size)? {
                if pad.holes && pad.moves.is_none() {
                    kept.raw = Some(Picture::new(pad.size, rgba));
                } else {
                    kept.picture = Some(self.images.add_premultiplied(pad.size.0, pad.size.1, rgba).map_err(told)?);
                }
            }
            self.pads.kept.insert(pad.look, kept);
        }
        self.fill_holes(scene.geometry().scale);
        self.lay_pads(scene);
        Ok(())
    }

    /// Frames look different. Returns whether something was put into the scene.
    pub(super) fn compose_pads(&mut self) -> bool {
        let scene = self.scene.clone();
        let any = self.fill_holes(scene.geometry().scale);
        if any {
            self.lay_pads(&scene);
        }
        any
    }

    /// Puts the far frames below what the page has painted over them.
    fn fill_holes(&mut self, scale: f32) -> bool {
        let mut any = false;
        for pad in &self.pads.all {
            // A process that is taken over could give one look to two sizes.
            let Some(kept) = self.pads.kept.get_mut(&pad.look).filter(|k| k.size == pad.size) else { continue };
            let Some(mut rgba) = kept.raw.as_ref().map(|p| p.pixels().to_vec()) else { continue };
            let (width, height) = kept.size;
            for (_, under) in self.far.under([pad.at.0.into(), pad.at.1.into(), width.into(), height.into()], scale, true) {
                under.lay(&mut rgba, width);
            }
            let made = self.images.add_premultiplied(width, height, rgba).ok();
            if let Some(old) = std::mem::replace(&mut kept.picture, made) {
                self.images.remove(old);
            }
            any = true;
        }
        any
    }

    fn lay_pads(&mut self, scene: &Scene) {
        let scale = scene.geometry().scale;
        let css = |px: f32| px / scale;
        let (mut list, mut parts, mut moving) = (DisplayList::new(), Vec::new(), Vec::new());
        for pad in &self.pads.all {
            let Some(kept) = self.pads.kept.get_mut(&pad.look).filter(|k| k.size == pad.size) else { continue };
            let (x, y) = (css(pad.at.0 as f32), css(pad.at.1 as f32));
            let (width, height) = (css(kept.size.0 as f32), css(kept.size.1 as f32));
            let Some(m) = &pad.moves else {
                if let Some(picture) = kept.picture {
                    list.image(picture, Rect::new(x, y, width, height), None, Sampling::Pixelated);
                    parts.push(PxRect::new(pad.at.0, pad.at.1, kept.size.0 as i32, kept.size.1 as i32));
                }
                continue;
            };
            // Its own corner is the origin of its list, so that it is on whole pixels
            // however far down it is.
            let area = Rect::new(0.0, 0.0, width, height);
            if let Some(picture) = kept.picture.take() {
                let mut list = DisplayList::new();
                list.image(picture, area, None, Sampling::Pixelated);
                let assets = RasterAssets::new(&list, self.fonts, &self.images);
                self.images.remove(picture);
                kept.band = Some(Arc::new(Band { list: Arc::new(list), assets, scale, page: current_job() }));
            }
            let Some(band) = kept.band.clone() else { continue };
            moving.push(MovingLayer {
                id: m.id,
                band,
                area,
                matrix: placed(m.matrix, (x, y)),
                stick: m.stick.map(|axes| axes.map(|s| StickAxis { at: s.at, size: s.size, start: s.start, end: s.end, hold: s.hold })),
                opacity: m.opacity,
                clip: m.clip.map(|[x, y, width, height]| Rect::new(x, y, width, height)),
                fixed: false,
            });
        }
        if parts.is_empty() {
            scene.put_layers(&[], None);
        } else {
            let assets = RasterAssets::new(&list, self.fonts, &self.images);
            scene.put_layers(&parts, Some(Band { list: Arc::new(list), assets, scale, page: current_job() }));
        }
        scene.put_moving(moving);
    }
}
