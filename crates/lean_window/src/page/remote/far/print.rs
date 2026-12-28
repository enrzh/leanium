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
use lean_shell::PicturePdf;

use super::nest::Whole;
use super::*;

/// Most bytes of the pictures of all frames for one job.
const MAX_PRINTED: usize = 128 << 20;
/// So long frames may take for these,
const FRAMES: Duration = Duration::from_secs(5);
/// and all of it. The browser waits no longer for a page that the user prints.
const ALL: Duration = Duration::from_secs(120);

/// Only spend picture memory on frames that can reach a printed sheet.
/// Clips are in page coordinates, sheet sizes in device pixels.
fn visible_on_paper(paper: &Sheets, [x, y, w, h]: [f32; 4]) -> bool {
    let (top, width, height) = paper.slice;
    w > 0.0
        && h > 0.0
        && x + w > 0.0
        && x * paper.scale < width as f32
        && y + h > top
        && (y - top) * paper.scale < height as f32
}

/// What is printed.
pub(super) struct Job {
    paper: Sheets,
    began: Instant,
    /// One request per frame and one memory and wait budget across all sheets.
    requested: BTreeSet<u32>,
    bytes: usize,
    remaining: Duration,
    waiting_since: Option<Instant>,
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
    ready: bool,
    /// One raster and the PDF written so far.
    sheet: Vec<u8>,
    done: PicturePdf,
}

/// Pictures for paper that a frame was asked for. It may still make one for an older job when
/// the next one begins, so each has the number of its job.
#[derive(Default)]
pub(super) struct Printing {
    /// The last job that it was asked for.
    job: u32,
    /// The most that the picture for that may be, until it is announced.
    asked: Option<(u32, u32)>,
    coming: Option<Arriving>,
}

/// A picture that is on its way. Of one for an older job only the length counts.
struct Arriving {
    job: u32,
    size: (u32, u32),
    left: usize,
    pixels: Vec<u8>,
}

impl Printing {
    fn ask(&mut self, job: u32, most: (u32, u32)) {
        (self.job, self.asked) = (job, Some(most));
    }

    /// Whether nothing more comes for the last job.
    fn is_over(&self) -> bool {
        self.asked.is_none() && self.coming.as_ref().is_none_or(|c| c.job != self.job)
    }

    fn begin(&mut self, job: u32, size: (u32, u32)) -> Result<(), String> {
        let is_one = match self.asked {
            _ if self.coming.is_some() => false,
            // Halves may be rounded in another way there.
            Some(most) if job == self.job => {
                self.asked = None;
                size.0 <= most.0.saturating_add(1) && size.1 <= most.1.saturating_add(1)
            }
            // It comes too late.
            _ => job < self.job,
        };
        if !is_one {
            return Err("a picture for paper that nobody asked for".into());
        }
        let left = (size.0 as usize).saturating_mul(size.1 as usize).saturating_mul(4);
        self.coming = Some(Arriving { job, size, left, pixels: Vec::new() });
        Ok(())
    }

    /// Takes the next pixels, and returns the picture if that was all of it.
    fn take(&mut self, bytes: &[u8]) -> Result<Option<Image>, String> {
        let Some(mut coming) = self.coming.take() else { return Ok(None) };
        coming.left = coming.left.checked_sub(bytes.len()).filter(|_| !bytes.is_empty()).ok_or("more pixels than it said")?;
        let is_late = coming.job != self.job;
        if is_late {
            coming.pixels = Vec::new();
        } else {
            coming.pixels.extend(bytes);
        }
        if coming.left > 0 {
            self.coming = Some(coming);
            return Ok(None);
        }
        Ok((!is_late).then_some((coming.size.0, coming.size.1, coming.pixels)))
    }
}

impl Far {
    fn say_page(&self, word: Word) {
        let message: FromBrowser<Down> = Sent::Own(Down::Far(word));
        let _ = self.page.send(0, &message);
    }

    /// The page is laid out for paper. `may`: the user prints it, or it may save files.
    pub(in crate::page::remote) fn print(&mut self, paper: Sheets, may: bool) {
        if let Some(mut job) = self.job.take() {
            // The first strip of each subsequent sheet begins with its dimensions.
            if job.paper.job == paper.job && job.asked && job.at == (paper.number, 0) && job.paper.number.checked_add(1) == Some(paper.number)
                && paper.geometry == job.paper.geometry && paper.scale == job.paper.scale {
                job.paper.number = paper.number;
                job.paper.slice = paper.slice;
                job.paper.last = paper.last;
                self.ask_frames(&mut job);
            }
            self.job = Some(job);
            return;
        }
        if !may || paper.number != 0 {
            return self.say_page(Word::Sheet(None));
        }
        self.jobs = self.jobs.saturating_add(1);
        let mut job = Job {
            done: PicturePdf::new(paper.geometry),
            paper,
            began: Instant::now(),
            requested: BTreeSet::new(),
            bytes: 0,
            remaining: FRAMES,
            waiting_since: None,
            waiting: BTreeSet::new(),
            pictures: BTreeMap::new(),
            woken: Vec::new(),
            at: (0, 0),
            asked: false,
            coming: None,
            ready: false,
            sheet: Vec::new(),
        };
        self.ask_frames(&mut job);
        self.job = Some(job);
    }

    /// Later sheets announce their bounds just before their first strip.
    fn ask_frames(&mut self, job: &mut Job) {
        if job.remaining.is_zero() {
            return;
        }
        let paper = &job.paper;
        let px = |css: f32| ((css * paper.scale).round() as u32).max(1);
        let visible: Vec<_> = self.frames.keys().copied().filter(|&number| {
            !job.requested.contains(&number)
                && self.on_paper(&paper.places, number).is_some_and(|place| visible_on_paper(paper, place.clip))
        }).collect();
        for number in visible {
            let Some(frame) = self.frames.get_mut(&number) else { continue };
            let Some(size) = frame.size.filter(|_| frame.open) else { continue };
            let (width, height) = (px(size.width), px(size.height));
            let pixels = u64::from(width) * u64::from(height);
            let all = job.bytes.saturating_add((pixels as usize).saturating_mul(4));
            if pixels > u64::from(MAX_PIXELS) || all > MAX_PRINTED {
                continue;
            }
            job.bytes = all;
            job.requested.insert(number);
            job.waiting.insert(number);
            if !frame.shown {
                job.woken.push(number);
            }
            frame.printing.ask(self.jobs, (width, height));
        }
        for number in &job.waiting {
            if job.woken.contains(number) {
                self.say_to(*number, Word::Shown(true));
            }
            self.say_to(*number, Word::Paper(self.jobs, paper.scale));
        }
        if !job.waiting.is_empty() {
            job.waiting_since = Some(Instant::now());
        }
    }

    /// A frame announces its picture for paper.
    pub(super) fn printed(&mut self, number: u32, job: u32, size: (u32, u32)) -> Result<(), String> {
        self.frames.get_mut(&number).map_or(Ok(()), |frame| frame.printing.begin(job, size))
    }

    /// Pixels of a frame, if they are of that picture. Else they are returned.
    pub(super) fn print_pixels(&mut self, number: u32, bytes: Vec<u8>) -> Result<Option<Vec<u8>>, String> {
        let Some(frame) = self.frames.get_mut(&number) else { return Ok(None) };
        if frame.printing.coming.is_none() {
            return Ok(Some(bytes));
        }
        if let Some((picture, job)) = frame.printing.take(&bytes)?.zip(self.job.as_mut()) {
            if job.waiting.remove(&number) {
                job.pictures.insert(number, picture);
            }
        }
        Ok(None)
    }

    /// The page begins a strip, or has more of it. What was not asked for is dropped.
    pub(super) fn sheet(&mut self, word: Word) {
        let Some(job) = self.job.as_mut().filter(|j| j.asked) else { return };
        let Some((width, height)) = job.paper.strip(job.at.0, job.at.1) else { return self.end_print(None) };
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
        // The first strip may arrive before the newly visible frames answer.
        job.ready = job.coming.as_ref().is_some_and(|all| all.len() == length);
    }

    /// Puts the frames below a strip, and that to the others.
    fn strip_is_there(&mut self) {
        let Some(mut job) = self.job.take() else { return };
        let Some((mut strip, size)) = job.coming.take().zip(job.paper.strip(job.at.0, job.at.1)) else { return };
        let (top, _, height) = job.paper.slice;
        let (scale, from) = (job.paper.scale, i64::from(job.at.1) * i64::from(STRIP));
        let part = [0, ((top * scale).round() as i64).saturating_add(from), size.0.into(), size.1.into()];
        let below = self.below(part, scale, |number, frame| {
            let picture = job.pictures.get(&number).map(|(w, h, p)| (*w, *h, p.as_slice()));
            Some((Shows::Nothing(false), self.on_paper(&job.paper.places, number)?, frame.size?, picture.or(Some((0, 0, &[][..])))))
        });
        for (what, picture) in below {
            what.under(picture).lay(&mut strip, size.0);
        }
        ground(&mut strip, [255; 3]);
        job.sheet.append(&mut strip);
        job.ready = false;
        (job.asked, job.at.1) = (false, job.at.1 + 1);
        if job.paper.strip(job.at.0, job.at.1).is_none() {
            let file = png(&std::mem::take(&mut job.sheet), size.0, height);
            let ok = file.and_then(|png| job.done.push(&png)).is_some();
            if !ok || job.paper.last {
                let done = std::mem::replace(&mut job.done, PicturePdf::new(job.paper.geometry));
                self.job = Some(job);
                return self.end_print(if ok { done.finish() } else { None });
            }
            job.at = (job.at.0.saturating_add(1), 0);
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
        if let Some(start) = job.waiting_since {
            let frames = &self.frames;
            job.waiting.retain(|n| frames.get(n).is_some_and(|f| f.open && !f.printing.is_over()));
            if !job.waiting.is_empty() && start.elapsed() < job.remaining {
                return;
            }
            job.remaining = job.remaining.saturating_sub(start.elapsed());
            job.waiting_since = None;
            job.waiting.clear();
            self.rest_again();
        }
        if self.job.as_ref().is_some_and(|j| j.ready) {
            self.strip_is_there();
        }
        let Some(job) = self.job.as_mut().filter(|j| !j.asked) else { return };
        job.asked = true;
        let at = job.at;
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
            self.file = Some((job.paper.job, job.paper.name, file));
        }
        // It holds what is on them.
        self.say_page(Word::Sheet(None));
    }

    /// Until when that waits at most.
    pub(in crate::page::remote) fn print_waits(&self) -> Option<Instant> {
        let job = self.job.as_ref()?;
        let end = job.began + ALL;
        let next = job.waiting_since.map_or(end, |start| end.min(start + job.remaining));
        Some(next + Duration::from_millis(1))
    }
}

/// A sheet without anything that is seen through, as a file.
fn png(rgba: &[u8], width: u32, height: u32) -> Option<Vec<u8>> {
    let mut pixmap = Pixmap::new(width, height).filter(|p| p.data().len() == rgba.len())?;
    pixmap.data_mut().copy_from_slice(rgba);
    Some(encode_png(&pixmap))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_frames_on_a_sheet_need_pictures() {
        let first = Sheets { scale: 2.0, slice: (0.0, 400, 200), ..Sheets::default() };
        let second = Sheets { number: 1, slice: (150.0, 400, 200), last: true, ..first.clone() };
        let later = [199.0, 145.0, 10.0, 10.0];
        assert!(!visible_on_paper(&first, later) && visible_on_paper(&second, later));
        let visible = |x, y, h| [&first, &second].into_iter().any(|sheet| visible_on_paper(sheet, [x, y, 10.0, h]));
        assert!(visible(-5.0, -5.0, 10.0) && visible(199.0, 145.0, 10.0));
        assert!(!visible(200.0, 0.0, 5.0) && !visible(0.0, 100.0, 50.0));
        assert!(!visible(0.0, 250.0, 10.0) && !visible(0.0, 10.0, 0.0));
    }

    #[test]
    fn a_picture_for_an_older_job_is_dropped() {
        let mut printing = Printing::default();
        assert!(printing.begin(0, (1, 1)).is_err(), "nobody has asked");
        printing.ask(1, (1, 1));
        // The window is larger for the next one, and the first picture is under way.
        printing.ask(2, (2, 1));
        printing.begin(1, (1, 1)).unwrap();
        assert!(!printing.is_over());
        assert_eq!(printing.take(&[1; 4]), Ok(None));
        printing.begin(2, (2, 1)).unwrap();
        assert_eq!(printing.take(&[2; 4]), Ok(None));
        assert_eq!(printing.take(&[2; 4]), Ok(Some((2, 1, vec![2; 8]))));
        assert!(printing.is_over());
        // Each is asked for once, and no more than so large.
        assert!(printing.begin(2, (2, 1)).is_err());
        printing.ask(3, (1, 1));
        assert!(printing.begin(4, (1, 1)).is_err());
        assert!(printing.begin(3, (9, 1)).is_err());
    }

    #[test]
    fn half_a_picture_is_not_kept_for_the_next_job() {
        let mut printing = Printing::default();
        printing.ask(1, (1, 2));
        printing.begin(1, (1, 2)).unwrap();
        assert_eq!(printing.take(&[1; 4]), Ok(None));
        printing.ask(2, (1, 1));
        assert!(printing.begin(2, (1, 1)).is_err(), "the first has to end");
        printing.asked = Some((1, 1));
        assert_eq!(printing.take(&[1; 4]), Ok(None));
        printing.begin(2, (1, 1)).unwrap();
        assert!(printing.take(&[1; 5]).is_err());
    }
}
