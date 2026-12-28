//! Print media is laid out at paper width. PDF pages remain raster pictures.
//! Other processes supply their frames only to the browser, never to this page.
use std::time::Instant;

use lean_ipc::far_frame::Place;
use lean_layout::{LayoutResult, Pagination, PrintPage};
use lean_paint::{encode_png, render, Color, DisplayList, RasterAssets};
use lean_style::MediaType;

use super::{PageSession, Update};
use crate::download::{Answer, Offer, Save};
use crate::pdf::PicturePdf;

/// Output budget, independent of sheet count.
pub const MOST_BYTES: usize = 64 << 20;

#[derive(Clone, Copy)]
struct Paper {
    viewport: (f32, f32),
    geometry: [f32; 5],
    scale: f32,
    backgrounds: bool,
}

impl Paper {
    fn new(
        (w, h): (f32, f32),
        [top, right, bottom, left]: [f32; 4],
        percent: u16,
        backgrounds: bool,
    ) -> Self {
        // Bound both the layout viewport and raster, including hostile page rules.
        let (w, h) = (w.clamp(32., 4096.), h.clamp(32., 4096.));
        let margins = |side: f32, a: f32, b: f32| {
            if a + b <= side - 16. {
                (a, side - a - b)
            } else {
                (0., side)
            }
        };
        let (left, width) = margins(w, left, right);
        let (top, height) = margins(h, top, bottom);
        let zoom = f32::from(percent.clamp(25, 200)) / 100.;
        let viewport = (width / zoom, height / zoom);
        let scale = zoom * 1.5_f32.min(3000. / width.max(height));
        Self {
            viewport,
            geometry: [w, h, left, top, width].map(|v| v * 0.75),
            scale,
            backgrounds,
        }
    }
    fn pixels(self, page: PrintPage) -> (u32, u32) {
        let px = |v: f32| (v * self.scale).ceil().clamp(1., 3001.) as u32;
        (px(self.viewport.0), px(page.height + page.heading()))
    }
}

/// A print layout retained while the browser composites remote frames.
pub struct Sheets {
    /// Metadata for just the current sheet.
    pub current: lean_ipc::paper::Sheets,
    layout: LayoutResult,
    pages: std::iter::Peekable<Pagination>,
    paper: Paper,
    page: PrintPage,
    painted: Option<Sheet>,
}

/// The current sheet painted twice to isolate remote frame holes.
pub struct Sheet {
    /// Black under remote frames.
    pub black: (DisplayList, RasterAssets),
    /// White under remote frames.
    pub white: (DisplayList, RasterAssets),
}

impl Sheets {
    fn start(name: String, places: Vec<Place>, layout: LayoutResult, paper: Paper) -> Option<Self> {
        let mut pages = layout.paginate(paper.viewport.1).peekable();
        let page = pages.next()?;
        let current = lean_ipc::paper::Sheets {
            name,
            places,
            scale: paper.scale,
            geometry: paper.geometry,
            ..Default::default()
        };
        let mut job = Self {
            current,
            layout,
            pages,
            paper,
            page,
            painted: None,
        };
        job.describe();
        Some(job)
    }
    fn describe(&mut self) {
        let (w, h) = self.paper.pixels(self.page);
        self.current.slice = (self.page.top - self.page.heading(), w, h);
        self.current.last = self.pages.peek().is_none();
    }

    /// Advance only on a request for the next sheet, dropping the old lists first.
    pub fn prepare(
        &mut self,
        session: &PageSession<'_>,
        number: u32,
    ) -> Option<(&lean_ipc::paper::Sheets, &Sheet)> {
        if self.current.number != number {
            if self.current.number.checked_add(1)? != number {
                return None;
            }
            self.page = self.pages.next()?;
            self.painted = None;
            self.current.number = number;
            self.describe();
        }
        if self.painted.is_none() {
            self.painted = session.paint(|_, fonts, images| {
                let make = |white: bool| {
                    let mut list = self
                        .layout
                        .print_list(fonts, self.page, self.paper.backgrounds);
                    if white {
                        session.nest_frames_on_white(&mut list)
                    } else {
                        session.nest_frames(&mut list)
                    }
                    let assets = RasterAssets::new(&list, fonts, images);
                    (list, assets)
                };
                Sheet {
                    black: make(false),
                    white: make(true),
                }
            });
        }
        Some((&self.current, self.painted.as_ref()?))
    }
}

impl PageSession<'_> {
    pub(super) fn print(
        &mut self,
        touched: Option<Instant>,
        keep: bool,
        backgrounds: bool,
        percent: u16,
    ) {
        // What is shown is a PDF file already.
        if let Some(file) = self.paper_file(touched) {
            if keep {
                self.paper_is_saved();
            }
            return self
                .updates
                .push(Update::Save(Save::Take(Offer::from(file))));
        }
        if self.services.borrow().paper.is_some() {
            self.failed_copy();
            return;
        }
        self.call("printing('beforeprint')");
        let (media, viewport, scroll, mut cx) = {
            let v = self.view.borrow();
            (v.cx.media, v.cx.viewport, v.scroll, v.cx.clone())
        };
        // Resolve @page against the default paper, before evaluating width queries for layout.
        cx.media = MediaType::Print;
        let mut size = (210. * 96. / 25.4, 297. * 96. / 25.4);
        cx.viewport = size;
        let mut margins = [48.; 4];
        {
            let mut services = self.services.borrow_mut();
            self.engine.doc(|doc| services.refresh_sheets(&cx, doc));
            services.sheets.page_geometry(&cx, &mut size, &mut margins);
        }
        let paper = Paper::new(size, margins, percent, backgrounds);
        self.change_media(MediaType::Print, paper.viewport, (0., 0.));
        let places: Vec<Place> = self
            .far_frames()
            .into_iter()
            .map(|p| Place { fixed: false, ..p })
            .collect();
        let (file, layout) = if places.is_empty() {
            (self.sheets_as_pdf(paper), None)
        } else {
            (None, self.view.borrow_mut().layout.take())
        };
        self.change_media(media, viewport, scroll);
        self.call("printing('afterprint')");
        let title = self.title().trim();
        let name = format!("{}.pdf", if title.is_empty() { "page" } else { title });
        if let Some(layout) = layout {
            self.sheets = Sheets::start(name, places, layout, paper).map(Box::new);
            return;
        }
        let Some(file) = file else {
            self.updates.push(Update::Save(Save::Failed {
                name,
                why: "Could not render the complete print job within the available resources"
                    .into(),
            }));
            return;
        };
        let answer = Answer::of(&name, "application/pdf", file, touched).made_in(&self.security);
        self.updates
            .push(Update::Save(Save::Take(Offer::from(answer))));
    }

    fn change_media(&mut self, media: MediaType, viewport: (f32, f32), scroll: (f32, f32)) {
        {
            let mut v = self.view.borrow_mut();
            v.cx.media = media;
            v.cx.viewport = viewport;
            v.scroll = scroll;
        }
        self.pending.size = true;
        self.pending.sheets = true;
        self.pending.layout = true;
        self.assets.sheets.check = true;
        self.restate();
        self.call("asked()");
        self.refresh_now();
    }

    /// Take the layout for a job requiring remote frame composition.
    pub fn take_sheets(&mut self) -> Option<Box<Sheets>> {
        self.sheets.take()
    }

    fn sheets_as_pdf(&self, paper: Paper) -> Option<Vec<u8>> {
        self.paint(|layout, fonts, images| {
            let mut file = PicturePdf::new(paper.geometry);
            for page in layout.paginate(paper.viewport.1) {
                let mut list = layout.print_list(fonts, page, paper.backgrounds);
                self.nest_frames(&mut list);
                let (w, h) = paper.pixels(page);
                let image = render(&list, images, fonts, w, h, paper.scale, Color::WHITE).ok()?;
                file.push(&encode_png(&image))?;
            }
            file.finish()
        })?
    }
}

#[test]
fn print_scale_changes_layout_not_paper() {
    let p = Paper::new((816., 1056.), [48.; 4], 75, false);
    assert_eq!(p.viewport, (960., 1280.));
    assert_eq!(p.geometry, [612., 792., 36., 36., 540.]);
    assert_eq!(p.scale, 1.125);
}
