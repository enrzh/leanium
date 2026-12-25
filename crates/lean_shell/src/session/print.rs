//! "Save as PDF": the page as it is laid out for the window, cut into sheets of
//! A4 and painted. It goes the way of a download.
//!
//! There is no `@media print`, text becomes pictures, and a line can be cut
//! where a sheet ends.

use std::time::Instant;

use lean_paint::{encode_png, render, Color, Rect};

use super::{PageSession, Update};
use crate::download::{Answer, Offer, Save};
use crate::pdf;

/// Most sheets of one file; a page that is longer is cut off.
const SHEETS: usize = 40;
/// Device pixels for a CSS pixel, and most of them across.
const SCALE: f32 = 1.5;
const MOST_ACROSS: f32 = 3000.0;
/// Most bytes of all pictures.
const MOST_BYTES: usize = 64 << 20;

impl PageSession<'_> {
    /// Sends the page to be saved as a PDF file. `touched` is when the user
    /// has asked for that.
    pub(super) fn print(&mut self, touched: Option<Instant>) {
        self.refresh_now();
        let size = self.view.borrow().viewport();
        let width = size.width.max(1.0);
        let scale = SCALE.min(MOST_ACROSS / width);
        let tall = (width * pdf::SHAPE).floor().max(1.0);
        let pictures = self.paint(|layout, fonts, images| -> Option<Vec<Vec<u8>>> {
            let long = layout.content_size().height.max(1.0);
            let (mut all, mut bytes) = (Vec::new(), 0usize);
            for i in 0..SHEETS {
                let top = i as f32 * tall;
                if top >= long || bytes >= MOST_BYTES {
                    break;
                }
                let height = tall.min(long - top);
                let mut list = layout.display_list(fonts, Rect::new(0.0, top, width, height));
                self.nest_frames(&mut list);
                let px = |css: f32| (css * scale).ceil().clamp(1.0, 8192.0) as u32;
                let picture = encode_png(&render(&list, images, fonts, px(width), px(height), scale, Color::WHITE).ok()?);
                bytes = bytes.saturating_add(picture.len());
                all.push(picture);
            }
            Some(all)
        });
        let Some(file) = pictures.flatten().and_then(|p| pdf::of_pictures(&p)) else { return };
        let title = self.title().trim();
        let name = format!("{}.pdf", if title.is_empty() { "page" } else { title });
        let answer = Answer::of(&name, "application/pdf", file, touched);
        self.updates.push(Update::Save(Save::Take(Offer::from(answer))));
    }
}
