//! "Save as PDF": the page as it is laid out for the window, with the styles of
//! `@media print`, cut into sheets of A4 and painted. It goes the way of a
//! download. A page hears of it by `beforeprint` and `afterprint`.
//!
//! Text becomes pictures, the layout is as wide as the window, not as the
//! sheet, and what frames show stays as on screen. A print style sheet of a
//! `<link>` that has not arrived by then is missed. A tab that shows a PDF file gives
//! that file. A frame that another process shows stays white: this one must not have its
//! pixels, so the browser would have to put the sheets together.

use std::time::Instant;

use lean_paint::{encode_png, render, Color, Rect};
use lean_style::MediaType;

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
        // What is shown is a PDF file already.
        if let Some(file) = self.paper_file(touched) {
            return self.updates.push(Update::Save(Save::Take(Offer::from(file))));
        }
        self.call("printing('beforeprint')");
        let (media, scroll) = {
            let v = self.view.borrow();
            (v.cx.media, v.scroll)
        };
        self.change_media(MediaType::Print);
        let file = self.sheets_as_pdf();
        // Whatever came of it, the page is for the screen again.
        self.change_media(media);
        self.view.borrow_mut().scroll = scroll;
        self.call("printing('afterprint')");
        let Some(file) = file else { return };
        let title = self.title().trim();
        let name = format!("{}.pdf", if title.is_empty() { "page" } else { title });
        let answer = Answer::of(&name, "application/pdf", file, touched).made_in(&self.security);
        self.updates.push(Update::Save(Save::Take(Offer::from(answer))));
    }

    /// Styles and lays out for another medium.
    fn change_media(&mut self, media: MediaType) {
        if std::mem::replace(&mut self.view.borrow_mut().cx.media, media) != media {
            self.pending.sheets = true;
            self.assets.sheets.check = true;
            self.restate();
            // `matchMedia('print')` has another answer.
            self.call("asked()");
        }
        self.refresh_now();
    }

    fn sheets_as_pdf(&mut self) -> Option<Vec<u8>> {
        let size = self.view.borrow().viewport();
        let width = size.width.max(1.0);
        let scale = SCALE.min(MOST_ACROSS / width);
        let tall = (width * pdf::SHAPE).floor().max(1.0);
        let pictures = self.paint(|layout, fonts, images| -> Option<Vec<Vec<u8>>> {
            let (mut all, mut bytes) = (Vec::new(), 0usize);
            for (top, height) in layout.sheets(tall, SHEETS) {
                if bytes >= MOST_BYTES {
                    break;
                }
                let mut list = layout.display_list(fonts, Rect::new(0.0, top, width, height));
                // Nothing is there of frames in other processes, instead of a black box.
                self.nest_frames_on_white(&mut list);
                let px = |css: f32| (css * scale).ceil().clamp(1.0, 8192.0) as u32;
                let picture = encode_png(&render(&list, images, fonts, px(width), px(height), scale, Color::WHITE).ok()?);
                bytes = bytes.saturating_add(picture.len());
                all.push(picture);
            }
            Some(all)
        });
        pictures.flatten().and_then(|p| pdf::of_pictures(&p))
    }
}
