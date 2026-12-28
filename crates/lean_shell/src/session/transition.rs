//! One same-document transition. Only the session owns the pictures. Neither
//! retained JS promises nor a previous layout keep them in the image store.
use std::rc::Rc;

use lean_js::DomView;
use lean_layout::TransitionImage;
use lean_paint::{render_region, Affine, Color, DeviceRect, ImageId, ImageStore, Rect};
use lean_style::{Display, ViewEffect};

use super::view::View;
use crate::script_host::Services;

struct Picture {
    store: Rc<ImageStore>,
    image: ImageId,
    rect: Rect,
}

impl Drop for Picture {
    fn drop(&mut self) {
        self.store.remove(self.image);
    }
}

#[derive(Default)]
struct Group {
    name: Rc<str>,
    old: Option<Picture>,
    new: Option<Picture>,
    group: ViewEffect,
    pair: ViewEffect,
    before: ViewEffect,
    after: ViewEffect,
}

#[derive(Default)]
pub(super) struct Transition {
    groups: Vec<Group>,
    background: Option<Picture>,
    root: ViewEffect,
    pub(super) suppressed: bool,
    generation: u64,
    pub(super) dirty: bool,
    old_pixels: u64,
    pixels: u64,
    elapsed: f64,
    pub images: Rc<[TransitionImage]>,
}

impl Transition {
    fn capture(&mut self, v: &View, old: bool) -> Option<()> {
        let size = v.viewport();
        let viewport = Rect::new(v.scroll.0, v.scroll.1, size.width, size.height);
        let fonts = v.fonts.as_ref()?;
        let store = &v.images.store;
        let scale = v.cx.device_pixel_ratio.clamp(0.5, 4.0);
        let parts = v.layout.as_ref()?.snapshots(fonts, viewport)?;
        self.background = None;
        self.pixels = self.old_pixels;
        self.groups.retain(|g| g.old.is_some());
        for g in &mut self.groups {
            g.new = None;
        }
        for part in parts {
            let r = part.rect;
            let x = (r.x.max(0.0) * scale).floor() as i32;
            let y = (r.y.max(0.0) * scale).floor() as i32;
            let w = ((r.right().min(size.width) * scale).ceil() as i32).saturating_sub(x);
            let h = ((r.bottom().min(size.height) * scale).ceil() as i32).saturating_sub(y);
            if w <= 0 || h <= 0 {
                continue;
            }
            let (width, height) = (w as u32, h as u32);
            // 64 MiB total, including the second capture and all named images.
            self.pixels = self
                .pixels
                .checked_add(u64::from(width) * u64::from(height))?;
            if self.pixels > 16 * 1024 * 1024 {
                return None;
            }
            let region = DeviceRect {
                x,
                y,
                width,
                height,
            };
            let pixels =
                render_region(&part.list, store, fonts, scale, Color::TRANSPARENT, region).ok()?;
            let image = store
                .add_premultiplied(width, height, pixels.data().to_vec())
                .ok()?;
            let rect = Rect::new(
                x as f32 / scale,
                y as f32 / scale,
                w as f32 / scale,
                h as f32 / scale,
            );
            let picture = Picture {
                store: store.clone(),
                image,
                rect,
            };
            if old && !part.name.is_empty() {
                self.old_pixels += u64::from(width) * u64::from(height);
            }
            if part.name.is_empty() {
                self.background = Some(picture);
            } else if let Some(g) = self.groups.iter_mut().find(|g| g.name == part.name) {
                g.new = Some(picture);
            } else {
                let mut g = Group {
                    name: part.name,
                    ..Default::default()
                };
                if old {
                    g.old = Some(picture);
                } else {
                    g.new = Some(picture);
                }
                self.groups.push(g);
            }
        }
        Some(())
    }

    fn style(&mut self, v: &View, dom: &DomView, services: &mut Services) -> Option<()> {
        let doc = dom.document;
        let root = doc.document_element()?;
        let styles = v.styles.as_ref()?;
        services.refresh_sheets(&v.cx, doc);
        let defined = |n| dom.is_defined(n);
        let sheets = services.sheets(&defined);
        let cx = sheets.dress(&v.cx, Some(&v.states));
        let effect = |name: &str| styles.view_effect(doc, &cx, &services.sheets, root, name);
        self.root = effect("view-transition");
        for g in &mut self.groups {
            let named = |kind: &str| effect(&format!("view-transition-{kind}({})", g.name));
            g.group = named("group");
            g.pair = named("image-pair");
            if g.old.is_some() {
                g.before = named("old");
            }
            if g.new.is_some() {
                g.after = named("new");
            }
        }
        Some(())
    }

    pub(super) fn computed(&self, which: &str, property: &str) -> Option<String> {
        let (effect, duration, old) = if which == "view-transition" {
            (&self.root, 0.0, None)
        } else {
            let (kind, name) = which.strip_suffix(')')?.split_once('(')?;
            let g = self.groups.iter().find(|g| &*g.name == name)?;
            let duration = g.group.duration(250.0);
            let pair = g.pair.duration(duration);
            match kind {
                "view-transition-group" => (&g.group, duration, None),
                "view-transition-image-pair" => (&g.pair, pair, None),
                "view-transition-old" if g.old.is_some() => {
                    (&g.before, g.before.duration(pair), Some(true))
                }
                "view-transition-new" if g.new.is_some() => {
                    (&g.after, g.after.duration(pair), Some(false))
                }
                _ => return None,
            }
        };
        let (mut style, progress, _) = effect.sample(self.elapsed, duration);
        if property == "animation-duration" && style.motion().animation_duration.is_empty() {
            return Some(format!("{}s", duration / 1000.0));
        }
        if let (Some(old), Some(t)) = (old, progress) {
            Rc::make_mut(&mut style.rare).opacity *= if old { 1.0 - t } else { t };
        }
        crate::computed::computed_value(&style, property, Default::default(), true)
    }

    fn sample(&mut self, ms: f64, viewport: Rect) -> bool {
        self.elapsed = ms;
        let mut images = Vec::new();
        if let Some(pic) = &self.background {
            images.push(TransitionImage {
                image: pic.image,
                rect: pic.rect,
                opacity: 1.0,
                matrix: Affine::translate(0.0, 0.0),
                pair: false,
                add: false,
            });
        }
        let (root, _, mut running) = self.root.sample(ms, 0.0);
        let top = TransitionImage::transform(&root, viewport);
        for g in &self.groups {
            let Some(first) = g.old.as_ref().or(g.new.as_ref()) else {
                continue;
            };
            let from = first.rect;
            let to = g.new.as_ref().map_or(from, |p| p.rect);
            let both = g.old.is_some() && g.new.is_some();
            let duration = g.group.duration(250.0);
            let (group, progress, moves) = g.group.sample(ms, duration);
            let pair_duration = g.pair.duration(duration);
            let (pair, _, paired) = g.pair.sample(ms, pair_duration);
            running |= moves && (both && from != to || progress.is_none())
                || paired && !pair.motion().animation_name.is_empty();
            let t = progress.unwrap_or(1.0);
            let mix = |x: f32, y: f32| x + t * (y - x);
            let r = Rect::new(
                mix(from.x, to.x),
                mix(from.y, to.y),
                mix(from.width, to.width),
                mix(from.height, to.height),
            );
            let matrix = top
                .concat(&TransitionImage::transform(&group, r))
                .concat(&TransitionImage::transform(&pair, r));
            let opacity = |s: &lean_style::ComputedStyle| {
                if s.layout.display == Display::None {
                    0.0
                } else {
                    s.rare.opacity
                }
            };
            let alpha = opacity(&root) * opacity(&group) * opacity(&pair);
            for (pic, effect, old) in [(&g.old, &g.before, true), (&g.new, &g.after, false)] {
                let Some(pic) = pic else { continue };
                let (style, fade, active) = effect.sample(ms, effect.duration(pair_duration));
                running |= active;
                let weight = match fade {
                    Some(p) if old => 1.0 - p,
                    Some(p) => p,
                    None => 1.0,
                };
                images.push(TransitionImage {
                    image: pic.image,
                    rect: r,
                    matrix: matrix.concat(&TransitionImage::transform(&style, r)),
                    opacity: (alpha * opacity(&style) * weight).clamp(0.0, 1.0),
                    pair: both && old,
                    add: both && !old,
                });
            }
        }
        self.images = images.into();
        running
    }
}

impl View {
    pub(super) fn transition_step(
        &mut self,
        services: &mut Services,
        dom: &DomView,
        phase: &str,
        ms: f64,
    ) -> Option<bool> {
        let previous = self.transition.take();
        let generation = self.generation;
        if previous.is_some() || phase == "old" {
            self.generation = self.generation.wrapping_add(1);
            self.edited = true;
        }
        if phase == "end" || self.cx.reduced_motion || !self.moves.is_on {
            return Some(phase == "old");
        }
        self.fonts.get_or_insert_with(lean_paint::FontContext::new);
        let size = self.viewport();
        let viewport = Rect::new(0.0, 0.0, size.width, size.height);
        let mut transition = if phase == "old" {
            Box::<Transition>::default()
        } else {
            previous?
        };
        let running = match phase {
            "old" => {
                transition.suppressed = true;
                transition.capture(self, true)?;
                transition.sample(0.0, viewport);
                true
            }
            "new" | "frame" => {
                transition.suppressed = false;
                let changed = transition.dirty
                    || generation != transition.generation
                    || !self.plays.damage.is_empty()
                    || self.images.canvases.borrow().is_drawn()
                    || self.styles.as_ref().is_some_and(|s| s.has_animations());
                if phase == "new" || changed {
                    transition.capture(self, false)?;
                    transition.style(self, dom, services)?;
                    transition.dirty = false;
                }
                transition.sample(if phase == "new" { 0.0 } else { ms }, viewport)
            }
            _ => return None,
        };
        if running {
            transition.generation = self.generation;
            self.transition = Some(transition);
        }
        Some(running)
    }
}
