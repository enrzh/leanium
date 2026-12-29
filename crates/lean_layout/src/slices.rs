//! Layout that makes room for other things.
//!
//! What is computed again is a copy of the page, so the page itself can be
//! painted all the time. Layout recurses, so it cannot simply be left: when
//! time is up, everything returns, and the next time it starts from the top.
//! Boxes that were finished are in the [`Memory`](crate::engine::Memory) then,
//! and a row of blocks goes on where it was left
//! ([`Partial`](crate::flow::Partial)).

use lean_dom::Document;
use lean_paint::FontContext;
use lean_style::StyleMap;

use crate::engine::Pace;
use crate::finish::{self, Walk};
use crate::update::{self, Change, Index, Update, Updated};
use crate::{build_boxes, ImageResolver, LayoutResult, Size};

/// How far [`LayoutResult::resize_until`] got.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub enum Progress {
    /// The layout is up to date.
    Done(Updated),
    /// It is the one from before; call it again.
    Pending,
}

/// What a page is made of, as the caller has it now.
pub struct Inputs<'a> {
    pub doc: &'a Document,
    pub map: &'a StyleMap,
    pub fonts: &'a FontContext,
    pub images: &'a dyn ImageResolver,
}

/// A page that is being laid out.
pub struct Pending {
    page: LayoutResult,
    stage: Stage,
    out: Updated,
    resized: bool,
    /// How often this was interrupted.
    slices: u32,
}

enum Stage {
    /// Boxes in the flow.
    Flow,
    /// Absolutely positioned boxes, from this one on.
    Absolute(usize),
    /// What painting needs.
    Finish(Option<Walk>),
    End,
}

/// Pages with fewer boxes than this, and as many times [`TEXT`] bytes of text,
/// take a few milliseconds at most.
pub const LONG: usize = 3000;
const TEXT: usize = 64;
/// Changes to fewer nodes than this are done at once.
const FEW: usize = 300;
/// After this many interruptions the slices become longer, in case nothing
/// ever gets done.
const PATIENCE: u32 = 256;
/// Boxes to visit between two questions.
const STEP: u32 = 256;

impl Pending {
    pub fn viewport(&self) -> Size {
        self.page.viewport
    }

    pub fn memory(&self) -> usize {
        self.page.memory_usage()
    }

    /// An offset that was set in the page.
    pub fn scrolled(&mut self) -> &mut std::collections::HashMap<u32, lean_paint::Point> {
        &mut self.page.scrolled
    }

    fn apply(&mut self, all: &Inputs, changes: &[Change], viewport: Size, first: bool) {
        let unfinished = !first;
        self.resized |= self.page.viewport != viewport;
        let mut u = Update::new(&mut self.page, all, viewport, unfinished);
        let done = u.apply(changes);
        self.out = self.out.max(u.out);
        let why = match done {
            Ok(()) => {
                self.stage = match (u.again, u.finish) {
                    (true, _) => Stage::Flow,
                    (_, true) => Stage::Finish(None),
                    _ => Stage::End,
                };
                return;
            }
            Err(why) => why,
        };
        let scrolled = std::mem::take(&mut self.page.scrolled);
        let skips = std::mem::take(&mut self.page.tree.skips);
        self.page = build_boxes(all.doc, all.map, all.images, viewport, skips);
        self.page.index = Some(Box::new(Index::new(&self.page, all.doc)));
        let borders = |en: &mut crate::engine::Engine| en.collapse_borders(0);
        self.page.with_engine(all.doc, all.fonts, None, borders);
        self.page.scrolled = scrolled;
        self.page.rebuilt = Some(why);
        self.out = Updated::Rebuilt;
        self.stage = Stage::Flow;
    }

    /// Goes on until time is up, and returns whether the page is finished.
    fn run(&mut self, all: &Inputs, ask: &mut dyn FnMut() -> bool) -> bool {
        // Twice as long with every slice, once that is needed.
        let late = self.slices.saturating_sub(PATIENCE).min(31);
        let least = 1u32 << late;
        let page = &mut self.page;
        loop {
            match &mut self.stage {
                stage @ Stage::Flow => {
                    update::reset_absolute(&mut page.tree);
                    let stopped =
                        page.with_engine(all.doc, all.fonts, Some(Pace::new(ask, least)), |en| {
                            en.run_flow();
                            en.stopped
                        });
                    if stopped {
                        update::keep_absolute(&mut page.tree, 0);
                        return false;
                    }
                    *stage = Stage::Absolute(0);
                }
                stage @ Stage::Absolute(_) => {
                    let Stage::Absolute(from) = *stage else {
                        continue;
                    };
                    let (to, stopped) =
                        page.with_engine(all.doc, all.fonts, Some(Pace::new(ask, least)), |en| {
                            (en.layout_absolute(from), en.stopped)
                        });
                    if stopped {
                        update::keep_absolute(&mut page.tree, to);
                        *stage = Stage::Absolute(to);
                        return false;
                    }
                    page.settle_memory();
                    *stage = Stage::Finish(None);
                }
                stage @ Stage::Finish(_) => {
                    let Stage::Finish(walk) = stage else { continue };
                    let (t, styles) = (&mut page.tree, &page.styles);
                    let walk = walk.get_or_insert_with(|| finish::start(t, styles, true));
                    if let Some((_, scroll)) = walk.step(t, styles, STEP.max(least)) {
                        page.content = finish::end(t, styles, page.viewport, &scroll);
                        *stage = Stage::End;
                    } else if ask() {
                        return false;
                    }
                }
                Stage::End => return true,
            }
        }
    }
}

/// Whether an update of a page may take long.
fn is_long(r: &LayoutResult, doc: &Document, changes: &[Change], size: Size, least: usize) -> bool {
    if r.tree.boxes.len() < least && r.tree.text.len() < least * TEXT {
        return false;
    }
    if r.viewport != size || least == 0 {
        return true;
    }
    let mut nodes = 0;
    for c in changes {
        nodes += match *c {
            Change::Inserted(n) => doc.descendants(n).take(FEW).count(),
            _ => 1,
        };
        if nodes >= FEW {
            return true;
        }
    }
    false
}

/// See [`LayoutResult::resize_until`]; pages with fewer than `least` boxes are
/// not interrupted.
pub fn advance(
    r: &mut LayoutResult,
    all: &Inputs,
    changes: &[Change],
    viewport: Size,
    least: usize,
    ask: &mut dyn FnMut() -> bool,
) -> Progress {
    if let Some(u) = r.full_update(all, changes, viewport) {
        return Progress::Done(u);
    }
    let mut p = match r.pending.take() {
        Some(mut p) => {
            if !changes.is_empty() || p.page.viewport != viewport {
                p.apply(all, changes, viewport, false);
            }
            p
        }
        None if changes.is_empty() && r.viewport == viewport => {
            return Progress::Done(Updated::Nothing);
        }
        None if !is_long(r, all.doc, changes, viewport, least) => {
            return Progress::Done(update::update(r, all, changes, viewport));
        }
        None => {
            let mut p = Box::new(Pending {
                page: r.copy(),
                stage: Stage::End,
                out: Updated::Nothing,
                resized: false,
                slices: 0,
            });
            p.apply(all, changes, viewport, true);
            p
        }
    };
    if !p.run(all, ask) {
        p.slices += 1;
        r.pending = Some(p);
        return Progress::Pending;
    }
    let mut page = p.page;
    if p.out > Updated::Nothing {
        page.complete(p.resized);
    }
    // They may have been scrolled meanwhile, or be gone.
    r.scrolled
        .retain(|node, _| page.scrolled.contains_key(node));
    page.scrolled = std::mem::take(&mut r.scrolled);
    page.page_scroll = r.page_scroll;
    page.texts.get_mut().inherit(r.texts.get_mut());
    *r = page;
    Progress::Done(p.out)
}

impl LayoutResult {
    /// A copy that will take the place of this one. It gets what is known
    /// about the boxes.
    fn copy(&mut self) -> LayoutResult {
        LayoutResult {
            tree: self.tree.clone(),
            styles: self.styles.clone(),
            images: self.images.clone(),
            fragments: self.fragments.clone(),
            texts: self.texts.get_mut().fork().into(),
            font_faces: self.font_faces.clone(),
            derived: self.derived.clone(),
            shown: self.shown.clone(),
            scrolled: self.scrolled.clone(),
            index: self.index.take(),
            transition: None,
            moves: self.moves.clone(),
            pending: None,
            chosen: None,
            marked: None,
            ..*self
        }
    }
}
