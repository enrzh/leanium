//! A page with far frames is printed. Its process has laid it out and paints the sheets, with
//! holes where the frames are; their processes give a picture each at the resolution of the
//! sheets; and here these come together, as for the window. Then it is a file of the page
//! like others that the user has asked for. See `lean_ipc::paper`.
//!
//! As in one process, the frames look as on the screen, not as their style sheets for paper
//! would have it. One that has not loaded, or does not answer in time, stays white.
//!
//! None of the processes is trusted with more than it has anyway. A page gets no pixels of its
//! frames, and nobody but the user gets the file. All that is announced has a limit, and
//! nothing comes that was not asked for: one job at a time, a strip after the other, one
//! picture of each frame, no larger than that is.

use lean_ipc::far_frame::MAX_PIXELS;
use lean_ipc::paper::{Sheets, STRIP};
use lean_paint::{encode_png, Pixmap};
use lean_shell::session::MOST_SHEET_BYTES;

use super::nest::Whole;
use super::*;

/// Most bytes of the pictures of all frames for one job.
const MAX_PRINTED: usize = 128 << 20;
/// So long frames may take for these,
const FRAMES: Duration = Duration::from_secs(5);
/// and all of it. The browser waits no longer for a page that the user prints.
const ALL: Duration = Duration::from_secs(120);

/// What is printed.
pub(super) struct Job {
    paper: Sheets,
    began: Instant,
    /// Frames whose pictures are to come, those that are there, and those that make one though
    /// they are out of sight.
    waiting: BTreeSet<u32>,
    pictures: BTreeMap<u32, Image>,
    woken: Vec<u32>,
    /// The sheet and the strip that come next, whether the page was asked for that, and what
    /// has come.
    at: (u32, u32),
    asked: bool,
    coming: Option<Vec<u8>>,
    /// The sheet as far as it is there, those that are done, and the bytes of these.
    sheet: Vec<u8>,
    done: Vec<Vec<u8>>,
    bytes: usize,
}

/// A picture for paper that a frame was asked for.
#[derive(Default)]
pub(super) struct Printing {
    /// The most that it may be, until it is announced.
    asked: Option<(u32, u32)>,
    coming: Option<Image>,
}

impl Printing {
    fn is_over(&self) -> bool {
        self.asked.is_none() && self.coming.is_none()
    }
}

impl Far {
    fn say_page(&self, word: Word) {
        let message: FromBrowser<Down> = Sent::Own(Down::Far(word));
        let _ = self.page.send(0, &message);
    }

    /// The page is laid out for paper. `may`: the user prints it, or it may save files.
    pub(in crate::page::remote) fn print(&mut self, paper: Sheets, may: bool) {
        if self.job.is_some() {
            // It has one at a time, too.
            return;
        }
        if !may || paper.all.is_empty() {
            return self.say_page(Word::Sheet(None));
        }
        let (mut bytes, mut waiting, mut woken) = (0usize, BTreeSet::new(), Vec::new());
        let px = |css: f32| ((css * paper.scale).round() as u32).max(1);
        for (&number, frame) in &mut self.frames {
            let Some(size) = frame.size.filter(|_| frame.open) else { continue };
            let (width, height) = (px(size.width), px(size.height));
            let pixels = u64::from(width) * u64::from(height);
            let all = bytes.saturating_add((pixels as usize).saturating_mul(4));
            if pixels > u64::from(MAX_PIXELS) || all > MAX_PRINTED {
                continue;
            }
            bytes = all;
            waiting.insert(number);
            if !frame.shown {
                woken.push(number);
            }
            // The one for the last job may still be under way: then it is as good.
            if frame.printing.is_over() {
                frame.printing.asked = Some((width, height));
            }
        }
        for number in &waiting {
            if woken.contains(number) {
                self.say_to(*number, Word::Shown(true));
            }
            self.say_to(*number, Word::Paper(paper.scale));
        }
        self.job = Some(Job {
            paper,
            began: Instant::now(),
            waiting,
            pictures: BTreeMap::new(),
            woken,
            at: (0, 0),
            asked: false,
            coming: None,
            sheet: Vec::new(),
            done: Vec::new(),
            bytes: 0,
        });
    }

    /// A frame announces its picture for paper.
    pub(super) fn printed(&mut self, number: u32, width: u32, height: u32) -> Result<(), String> {
        let Some(frame) = self.frames.get_mut(&number) else { return Ok(()) };
        match frame.printing.asked.take() {
            // Halves may be rounded in another way there.
            Some(most) if width <= most.0 + 1 && height <= most.1 + 1 => frame.printing.coming = Some((width, height, Vec::new())),
            _ => return Err("a picture for paper that nobody asked for".into()),
        }
        Ok(())
    }

    /// Pixels of a frame, if they are of that picture. Else they are returned.
    pub(super) fn print_pixels(&mut self, number: u32, bytes: Vec<u8>) -> Result<Option<Vec<u8>>, String> {
        let Some(frame) = self.frames.get_mut(&number) else { return Ok(None) };
        let Some((width, height, mut all)) = frame.printing.coming.take() else { return Ok(Some(bytes)) };
        let length = width as usize * height as usize * 4;
        if bytes.is_empty() || all.len() + bytes.len() > length {
            return Err("more pixels than it said".into());
        }
        all.extend(bytes);
        if all.len() < length {
            frame.printing.coming = Some((width, height, all));
        } else if let Some(job) = &mut self.job {
            if job.waiting.remove(&number) {
                job.pictures.insert(number, (width, height, all));
            }
        }
        Ok(None)
    }

    /// The page begins a strip, or has more of it. What was not asked for is dropped.
    pub(super) fn sheet(&mut self, word: Word) {
        let Some(job) = self.job.as_mut().filter(|j| j.asked) else { return };
        let Some((width, height)) = job.paper.strip(job.at.0, job.at.1) else { return };
        let length = width as usize * height as usize * 4;
        match (word, job.coming.take()) {
            (Word::Picture(w, h), None) if (w, h) == (width, height) => job.coming = Some(Vec::new()),
            (Word::Pixels(bytes), Some(mut all)) if !bytes.is_empty() && all.len() + bytes.len() <= length => {
                all.extend(bytes);
                job.coming = Some(all);
            }
            // Not what it said. There is no file then.
            _ => return self.end_print(None),
        }
        if self.job.as_ref().is_some_and(|j| j.coming.as_ref().is_some_and(|all| all.len() == length)) {
            self.strip_is_there();
        }
    }

    /// Puts the frames below a strip, and that to the others.
    fn strip_is_there(&mut self) {
        let Some(mut job) = self.job.take() else { return };
        let Some((mut strip, size)) = job.coming.take().zip(job.paper.strip(job.at.0, job.at.1)) else { return };
        let Some(&(top, _, height)) = job.paper.all.get(job.at.0 as usize) else { return };
        let (scale, from) = (job.paper.scale, i64::from(job.at.1) * i64::from(STRIP));
        let part = [0, ((top * scale).round() as i64).saturating_add(from), size.0.into(), size.1.into()];
        let below = self.below(part, scale, |number, frame| {
            let picture = job.pictures.get(&number).map(|(w, h, p)| (*w, *h, p.as_slice()));
            Some((Shows::Nothing(false), self.on_paper(&job.paper.places, number)?, frame.size?, picture.or(Some((0, 0, &[][..])))))
        });
        for (_, under) in below {
            under.lay(&mut strip, size.0);
        }
        ground(&mut strip, [255; 3]);
        job.sheet.append(&mut strip);
        (job.asked, job.at.1) = (false, job.at.1 + 1);
        if job.paper.strip(job.at.0, job.at.1).is_none() {
            let file = png(&std::mem::take(&mut job.sheet), size.0, height);
            job.at = (job.at.0 + 1, 0);
            job.bytes = job.bytes.saturating_add(file.as_ref().map_or(0, Vec::len));
            let (more, is_whole) = (job.at.0 < job.paper.all.len() as u32 && job.bytes < MOST_SHEET_BYTES, file.is_some());
            job.done.extend(file);
            if !is_whole || !more {
                let file = Some(&job.done).filter(|_| is_whole).and_then(|all| lean_shell::pdf_of_pictures(all));
                self.job = Some(job);
                return self.end_print(file);
            }
        }
        self.job = Some(job);
    }

    /// Where a frame is on the page as that is laid out for paper.
    fn on_paper(&self, places: &[Place], number: u32) -> Option<Whole> {
        let frame = self.frames.get(&number)?;
        match frame.parent {
            Some(parent) => Some(self.on_paper(places, parent)?.inner(frame.place?)),
            None => places.iter().find(|p| p.frame == number && frame.holder.is_none()).map(|p| Whole::of(*p)),
        }
    }

    /// Goes on with what is printed.
    pub(super) fn step_print(&mut self) {
        let Some(job) = &mut self.job else { return };
        if job.began.elapsed() > ALL {
            return self.end_print(None);
        }
        let frames = &self.frames;
        job.waiting.retain(|n| frames.get(n).is_some_and(|f| f.open && !f.printing.is_over()));
        if job.asked || (!job.waiting.is_empty() && job.began.elapsed() < FRAMES) {
            return;
        }
        // What comes now is too late.
        job.waiting.clear();
        job.asked = true;
        let at = job.at;
        self.rest_again();
        self.say_page(Word::Sheet(Some(at)));
    }

    /// Frames that are out of sight need not go on.
    fn rest_again(&mut self) {
        for number in self.job.as_mut().map(|j| std::mem::take(&mut j.woken)).unwrap_or_default() {
            if self.frames.get(&number).is_some_and(|f| !f.shown) {
                self.say_to(number, Word::Shown(false));
            }
        }
    }

    fn end_print(&mut self, file: Option<Vec<u8>>) {
        self.rest_again();
        if let Some(job) = self.job.take() {
            self.file = Some((job.paper.name, file));
        }
        // It holds what is on them.
        self.say_page(Word::Sheet(None));
    }

    /// Until when that waits at most.
    pub(in crate::page::remote) fn print_waits(&self) -> Option<Instant> {
        self.job.as_ref().map(|j| j.began + if j.asked { ALL } else { FRAMES } + Duration::from_millis(1))
    }
}

/// A sheet without anything that is seen through, as a file.
fn png(rgba: &[u8], width: u32, height: u32) -> Option<Vec<u8>> {
    let mut pixmap = Pixmap::new(width, height).filter(|p| p.data().len() == rgba.len())?;
    pixmap.data_mut().copy_from_slice(rgba);
    Some(encode_png(&pixmap))
}
