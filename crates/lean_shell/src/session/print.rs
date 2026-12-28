//! Print media is laid out at paper width. Ordinary sheets go directly to PDF.
//! Other processes supply their frames only to the browser, never to this page.
use std::collections::{HashMap, VecDeque};
use std::time::Instant;

use lean_ipc::far_frame::Place;
use lean_layout::PrintPage;
use lean_paint::{pdf::Pdf, DisplayList, RasterAssets};
use lean_style::MediaType;

use super::{PageSession, Update};
use crate::download::{Answer, Offer, Save};
use lean_dom::atoms as a;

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

// Bound repeated traversal, even when almost nothing is emitted.
struct Budget {
    began: Instant,
    work: usize,
    bytes: usize,
}

impl Budget {
    fn new() -> Self {
        Self {
            began: Instant::now(),
            work: 64_000_000,
            bytes: 256 << 20,
        }
    }

    fn check(&self, cancelled: bool) -> Option<()> {
        (!cancelled && self.began.elapsed().as_secs() < 30).then_some(())
    }

    fn charge(&mut self, boxes: usize, bytes: usize, cancelled: bool) -> Option<()> {
        self.work = self.work.checked_sub(boxes.max(32_000))?;
        self.bytes = self.bytes.checked_sub(bytes)?;
        self.check(cancelled)
    }
}

/// Frozen before returning to screen media. No strip needs the live session.
pub struct Sheets {
    /// Metadata for just the current sheet.
    pub current: lean_ipc::paper::Sheets,
    pages: VecDeque<((f32, u32, u32), Sheet)>,
}

/// The current sheet painted twice to isolate remote frame holes.
pub struct Sheet {
    /// Black under remote frames.
    pub black: (DisplayList, RasterAssets),
    /// White under remote frames.
    pub white: (DisplayList, RasterAssets),
}

impl Sheets {
    fn start(
        session: &PageSession<'_>,
        job: u64,
        name: String,
        places: Vec<Place>,
        paper: Paper,
    ) -> Option<Self> {
        session.paint(|layout, fonts, images| {
            let mut budget = Budget::new();
            budget.check(session.cancel.is_cancelled())?;
            let stats = layout.stats();
            let boxes = stats
                .boxes
                .saturating_add(stats.lines)
                .saturating_add(stats.text_runs);
            let mut pages = VecDeque::new();
            for (page, mut black) in
                layout.print_lists(fonts, paper.viewport.1, paper.backgrounds, false)
            {
                let mut white = black.clone();
                session.nest_frames(&mut black);
                session.nest_frames_on_white(&mut white);
                budget.charge(
                    boxes,
                    black.memory_usage().saturating_add(white.memory_usage()),
                    session.cancel.is_cancelled(),
                )?;
                let (w, h) = paper.pixels(page);
                let assets = RasterAssets::new(&black, fonts, images);
                let on_white = RasterAssets::like(&assets, &white, fonts, images);
                pages.push_back((
                    (page.top - page.heading(), w, h),
                    Sheet {
                        black: (black, assets),
                        white: (white, on_white),
                    },
                ));
            }
            let current = lean_ipc::paper::Sheets {
                job,
                name,
                places,
                scale: paper.scale,
                geometry: paper.geometry,
                slice: pages.front()?.0,
                last: pages.len() == 1,
                ..Default::default()
            };
            budget.check(session.cancel.is_cancelled())?;
            Some(Self { current, pages })
        })?
    }

    /// Advance sequentially, releasing each completed sheet.
    pub fn prepare(&mut self, number: u32) -> Option<(&lean_ipc::paper::Sheets, &Sheet)> {
        if self.current.number != number {
            if self.current.number.checked_add(1)? != number || self.current.last {
                return None;
            }
            self.pages.pop_front();
            self.current.slice = self.pages.front()?.0;
            self.current.number = number;
            self.current.last = self.pages.len() == 1;
        }
        Some((&self.current, &self.pages.front()?.1))
    }
}

fn reply(job: u64, what: Save) -> Update {
    if job == 0 && !matches!(what, Save::Failed { .. }) {
        Update::Save(what)
    } else {
        Update::Printed(job, what)
    }
}

impl PageSession<'_> {
    pub(super) fn print(
        &mut self,
        job: u64,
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
            return self.updates.push(reply(job, Save::Take(Offer::from(file))));
        }
        if self.services.borrow().paper.is_some() {
            self.failed_copy();
            self.updates.push(reply(
                job,
                Save::Failed {
                    name: "page.pdf".into(),
                    why: "Could not copy the PDF".into(),
                },
            ));
            return;
        }
        self.call("printing('beforeprint')");
        let (media, viewport, scroll, scrolls, scrolled, glides, mut cx) = {
            let mut v = self.view.borrow_mut();
            (
                v.cx.media,
                v.cx.viewport,
                v.scroll,
                v.scrolls.clone(),
                std::mem::take(&mut v.scrolled),
                std::mem::take(&mut v.glides),
                v.cx.clone(),
            )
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
        self.collect_print_pictures();
        let places: Vec<Place> = self
            .far_frames()
            .into_iter()
            .map(|p| Place { fixed: false, ..p })
            .collect();
        let title = self.title().trim();
        let name = format!("{}.pdf", if title.is_empty() { "page" } else { title });
        let (file, sheets) = if places.is_empty() {
            (self.sheets_as_pdf(paper), None)
        } else {
            (None, Sheets::start(self, job, name.clone(), places, paper))
        };
        {
            let mut v = self.view.borrow_mut();
            v.scrolls = scrolls;
            v.scrolled = scrolled;
            v.glides = glides;
        }
        self.change_media(media, viewport, scroll);
        if let Some(sheets) = sheets {
            self.sheets = Some(Box::new(sheets));
            // Other processes have yet to supply their frame pictures.
            return;
        }
        self.finish_print();
        let Some(file) = file else {
            self.updates.push(reply(
                job,
                Save::Failed {
                    name,
                    why: "Could not render the complete print job within the available resources"
                        .into(),
                },
            ));
            return;
        };
        let answer = Answer::of(&name, "application/pdf", file, touched).made_in(&self.security);
        self.updates
            .push(reply(job, Save::Take(Offer::from(answer))));
    }

    /// The browser has finished or cancelled frame composition.
    pub fn finish_print(&mut self) {
        self.call("printing('afterprint')");
    }

    fn collect_print_pictures(&mut self) {
        let (done, replies) = std::sync::mpsc::channel();
        let guests = self.services.borrow().frames.request_print_pictures(&done);
        drop(done);
        if guests {
            if let super::Engine::Live(live) = &mut self.engine {
                live.step_guests(Instant::now());
            }
        }
        // One deadline for all frame threads, including any that get stuck.
        let until = Instant::now() + std::time::Duration::from_secs(5);
        while !self.cancel.is_cancelled()
            && replies
                .recv_timeout(until.saturating_duration_since(Instant::now()))
                .is_ok()
        {}
        if self.services.borrow_mut().receive_frames() {
            self.show_drawn();
            self.refresh_now();
        }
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

    /// Take the frozen sheets for remote frame composition.
    pub fn take_sheets(&mut self) -> Option<Box<Sheets>> {
        self.sheets.take()
    }

    fn sheets_as_pdf(&self, paper: Paper) -> Option<Vec<u8>> {
        self.paint(|layout, fonts, images| {
            let mut budget = Budget::new();
            budget.check(self.cancel.is_cancelled())?;
            let stats = layout.stats();
            let boxes = stats
                .boxes
                .saturating_add(stats.lines)
                .saturating_add(stats.text_runs);
            let mut links = HashMap::new();
            let encoding = self.services.borrow().encoding;
            let lang = self.engine.doc(|doc| {
                let mut room = 2usize << 20;
                for node in doc
                    .descendants(doc.root())
                    .filter(|&n| doc.tag(n) == Some(a::A))
                    .take(8192)
                {
                    let Some(href) = doc.attr(node, a::HREF).filter(|h| h.len() <= 8192) else {
                        continue;
                    };
                    let Some(url) =
                        super::resolve_link_in(&self.page_url, &self.base, href, encoding)
                    else {
                        continue;
                    };
                    if !matches!(url.scheme(), "http" | "https")
                        || !url.username().is_empty()
                        || url.password().is_some()
                    {
                        continue;
                    }
                    let Some(left) = room.checked_sub(url.as_str().len()) else {
                        break;
                    };
                    room = left;
                    links.insert(node.index() as u32, url);
                }
                doc.document_element()
                    .and_then(|n| doc.attr_by_name(n, "lang"))
                    .filter(|s| s.len() <= 128)
                    .unwrap_or("")
                    .to_owned()
            });
            let mut file = Pdf::new(paper.geometry, self.title(), &lang, MOST_BYTES)?;
            for (page, mut list) in
                layout.print_lists(fonts, paper.viewport.1, paper.backgrounds, true)
            {
                self.nest_frames(&mut list);
                budget.charge(boxes, list.memory_usage(), self.cancel.is_cancelled())?;
                let heading = page.heading();
                let area = lean_paint::Rect::new(0., 0., paper.viewport.0, page.height + heading);
                let hits = if links.is_empty() {
                    Vec::new()
                } else {
                    self.engine.doc(|doc| {
                        list.print_links(fonts, area, |node| {
                            let node = lean_dom::NodeId::from_index(node as usize)?;
                            doc.ancestors(node)
                                .take(128)
                                .find(|&n| doc.tag(n) == Some(a::A))
                                .map(|n| n.index() as u32)
                                .filter(|id| links.contains_key(id))
                        })
                    })
                };
                let annotations = hits
                    .into_iter()
                    .filter_map(|(r, id)| Some((r, links.get(&id)?.as_str())));
                file.sheet(
                    &list,
                    fonts,
                    images,
                    (paper.viewport.0, page.height + heading),
                    paper.scale,
                    annotations,
                )?;
            }
            budget.check(self.cancel.is_cancelled())?;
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

#[test]
fn print_work_is_bounded_even_for_empty_sheets() {
    let mut budget = Budget::new();
    assert!(budget.charge(0, 0, true).is_none());
    assert!((0..2100).any(|_| budget.charge(0, 0, false).is_none()));
    assert!(Budget::new().charge(0, usize::MAX, false).is_none());
}
