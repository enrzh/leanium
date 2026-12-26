//! "Save as PDF": the page as it is laid out for the window, with the styles of
//! `@media print`, cut into sheets of A4 and painted. It goes the way of a
//! download. A page hears of it by `beforeprint` and `afterprint`.
//!
//! Text becomes pictures, the layout is as wide as the window, not as the
//! sheet, and what frames show stays as on screen. A print style sheet of a
//! `<link>` that has not arrived by then is missed. A tab that shows a PDF file gives
//! that file. If other processes show frames of it, this one must not have their pixels: then
//! it only keeps the sheets ([`Sheets`]) for the browser, which puts all together, see
//! `lean_ipc::paper`.

use std::time::Instant;

use lean_ipc::far_frame::Place;
use lean_ipc::paper::MAX_SHEETS as SHEETS;
use lean_paint::{encode_png, render, Color, DisplayList, RasterAssets, Rect};
use lean_style::MediaType;

use super::{PageSession, Update};
use crate::download::{Answer, Offer, Save};
use crate::pdf;

/// Device pixels for a CSS pixel, and most of them across.
const SCALE: f32 = 1.5;
const MOST_ACROSS: f32 = 3000.0;
/// Most bytes of all pictures.
pub const MOST_BYTES: usize = 64 << 20;

/// A page that has frames of other processes, as it is laid out for paper.
pub struct Sheets {
    /// The name for the file.
    pub name: String,
    /// Pixels for a CSS pixel.
    pub scale: f32,
    /// The sheets. A page that is longer than so many is cut off.
    pub all: Vec<Sheet>,
    /// Where these frames are.
    pub places: Vec<Place>,
}

/// A sheet that is not painted yet.
pub struct Sheet {
    /// Where it begins on the page.
    pub top: f32,
    /// Width and height in pixels.
    pub size: (u32, u32),
    /// What is on it, with black where these frames are.
    pub black: (DisplayList, RasterAssets),
    /// The same with white there.
    pub white: (DisplayList, RasterAssets),
}

impl PageSession<'_> {
    /// Sends the page as a PDF file, to be saved or (without `keep`) printed. `touched` is
    /// when the user has asked for that.
    pub(super) fn print(&mut self, touched: Option<Instant>, keep: bool) {
        // What is shown is a PDF file already.
        if let Some(file) = self.paper_file(touched) {
            if keep {
                self.paper_is_saved();
            }
            return self.updates.push(Update::Save(Save::Take(Offer::from(file))));
        }
        if self.services.borrow().paper.is_some() {
            self.failed_copy();
            return;
        }
        self.call("printing('beforeprint')");
        let (media, scroll) = {
            let v = self.view.borrow();
            (v.cx.media, v.scroll)
        };
        self.change_media(MediaType::Print);
        // What does not scroll is painted once, at the top of the page.
        let places: Vec<Place> = self.far_frames().into_iter().map(|p| Place { fixed: false, ..p }).collect();
        let is_whole = places.is_empty();
        let (file, sheets) = if is_whole { (self.sheets_as_pdf(), None) } else { (None, self.sheets_with_holes()) };
        // Whatever came of it, the page is for the screen again.
        self.change_media(media);
        self.view.borrow_mut().scroll = scroll;
        self.call("printing('afterprint')");
        let title = self.title().trim();
        let name = format!("{}.pdf", if title.is_empty() { "page" } else { title });
        if let Some((scale, all)) = sheets {
            self.sheets = Some(Box::new(Sheets { name, scale, all, places }));
            return;
        }
        let Some(file) = file else { return };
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

    /// Width and height of a sheet in CSS pixels, and pixels for each of these.
    fn sheet_size(&self) -> (f32, f32, f32) {
        let width = self.view.borrow().viewport().width.max(1.0);
        (width, (width * pdf::SHAPE).floor().max(1.0), SCALE.min(MOST_ACROSS / width))
    }

    /// What was printed last, if the browser has to put it together.
    pub fn take_sheets(&mut self) -> Option<Box<Sheets>> {
        self.sheets.take()
    }

    fn sheets_with_holes(&mut self) -> Option<(f32, Vec<Sheet>)> {
        let (width, tall, scale) = self.sheet_size();
        let all = self.paint(|layout, fonts, images| {
            let sheet = |(top, height)| {
                let list = |white: bool| {
                    let mut list = layout.display_list(fonts, Rect::new(0.0, top, width, height));
                    if white { self.nest_frames_on_white(&mut list) } else { self.nest_frames(&mut list) }
                    let assets = RasterAssets::new(&list, fonts, images);
                    (list, assets)
                };
                Sheet { top, size: (pixels(width, scale), pixels(height, scale)), black: list(false), white: list(true) }
            };
            layout.sheets(tall, SHEETS).into_iter().map(sheet).collect()
        });
        Some((scale, all?))
    }

    fn sheets_as_pdf(&mut self) -> Option<Vec<u8>> {
        let (width, tall, scale) = self.sheet_size();
        let pictures = self.paint(|layout, fonts, images| -> Option<Vec<Vec<u8>>> {
            let (mut all, mut bytes) = (Vec::new(), 0usize);
            for (top, height) in layout.sheets(tall, SHEETS) {
                if bytes >= MOST_BYTES {
                    break;
                }
                let mut list = layout.display_list(fonts, Rect::new(0.0, top, width, height));
                self.nest_frames(&mut list);
                let picture = encode_png(&render(&list, images, fonts, pixels(width, scale), pixels(height, scale), scale, Color::WHITE).ok()?);
                bytes = bytes.saturating_add(picture.len());
                all.push(picture);
            }
            Some(all)
        });
        pictures.flatten().and_then(|p| pdf::of_pictures(&p))
    }
}

/// The size of a sheet in pixels, along one side.
fn pixels(css: f32, scale: f32) -> u32 {
    (css * scale).ceil().clamp(1.0, 8192.0) as u32
}
