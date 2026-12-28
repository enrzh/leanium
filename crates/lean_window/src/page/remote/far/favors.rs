//! What far frames ask of the user: dialogs, files, and to save something. Lists are
//! with what is said of a frame, as the place matters there. Also what the window draws
//! over them: scrollbars, the controls of players, and marks of what was found.
//!
//! All that is asked needs a press in a frame of the same process: one that the browser has
//! sent there itself, not long ago. Who asks, and what the sandbox of that document
//! allows, is what the browser knows of it. The document has to be under all sandboxes
//! of the frame with the press: else one in a sandbox could speak for another frame of
//! its process.
//!
//! Dialogs are for documents of the origin of the page alone, so for a far frame only if
//! it is in one of another site in turn. The page process and that of the frame keep to
//! that as well, but one that was taken over may not.

use lean_ipc::favor::{Ask, Deed, Favor, Post, Reply, Saved};
use lean_shell::bars::Bar;
use lean_shell::controls::PlayerControls;
use lean_shell::download::Save;
use lean_shell::session::Found;

use super::*;

impl Far {
    /// A frame of a process in which the user has just pressed something and in which the
    /// document `by` can be. It is the one that shows that if there are several.
    fn pressed_in(&mut self, site: u32, documents: &Documents, by: u32) -> Option<&mut Frame> {
        let pressed = self.frames.values_mut().filter(|f| f.open && f.site == Some(site) && f.is_pressed() && documents.get_in(f.room, by).is_some());
        pressed.max_by_key(|f| f.document == by)
    }

    /// Takes in what a process asks for one of its frames, or for a document in one.
    pub(super) fn favor(&mut self, site: u32, process: &mut Process, about: u64, message: Up) -> Result<(), String> {
        match message {
            Up::Ask(question) => {
                // Nobody asks whether a frame may be left.
                if question.ask == Ask::Leave || self.pressed_in(site, &process.documents, question.document).is_none() {
                    return process.send(0, Down::Answer(Reply { number: question.number, ..Reply::default() }));
                }
                process.consent(question, &self.home.first())
            }
            Up::Saved(saved) => {
                if let Saved::Head { by, .. } | Saved::Lost { by, .. } | Saved::Form { post: Post { by, .. }, .. } = &saved {
                    process.desk.press = self.pressed_in(site, &process.documents, *by).and_then(|f| f.pressed.take());
                }
                process.desk.save(saved)?;
                for (post, touched) in process.forms_there() {
                    self.leads(process, post, touched);
                }
                Ok(())
            }
            Up::Favor(Favor::Post(post)) => {
                let touched = self.pressed_in(site, &process.documents, post.by).and_then(|f| f.pressed.take());
                self.leads(process, post, touched);
                Ok(())
            }
            Up::Favor(Favor::Save { url, name, by }) => {
                let Some(mut to) = process.documents.get(by).and_then(|who| who.download(&url, name)) else { return Ok(()) };
                if let Some(frame) = self.pressed_in(site, &process.documents, by) {
                    to.touched = frame.pressed.take();
                    self.out.push(Update::Save(Save::Fetch(to)));
                }
                Ok(())
            }
            Up::Favor(Favor::Files { ask, multiple, folder }) => {
                let number = u32::try_from(about).ok().and_then(|room| self.find(site, room));
                match number.and_then(|n| self.frames.get_mut(&n)).filter(|f| f.is_pressed()) {
                    Some(frame) => {
                        frame.pressed = None;
                        self.out.push(process.ask_files(about, ask, (multiple, folder)));
                        Ok(())
                    }
                    None => process.send(about, Down::Deed(Deed::Files { ask, files: Vec::new() })),
                }
            }
            Up::Favor(Favor::Marks(marks)) => {
                let number = u32::try_from(about).ok().and_then(|room| self.find(site, room));
                if let Some(frame) = number.and_then(|n| self.frames.get_mut(&n)) {
                    let Overlay { bars, players, found, found_now, .. } = crate::favors::overlay(marks);
                    // The rest is in the picture.
                    frame.marks = Overlay { bars, players, found, found_now, ..Overlay::default() };
                    self.marked = true;
                    number.into_iter().for_each(|n| self.found_moved(n));
                }
                Ok(())
            }
            Up::Favor(Favor::Found { count, more, at }) => {
                if let Some(number) = u32::try_from(about).ok().and_then(|room| self.find(site, room)) {
                    self.frame_found(number, Found { count: count as usize, more, at: at.map(|at| at as usize) });
                }
                Ok(())
            }
            _ => Err("it speaks like a page".into()),
        }
    }

    /// A form with files, or a long one, leads the tab of the page or a new one elsewhere, if
    /// the user has pressed something there and no sandbox forbids it.
    fn leads(&mut self, process: &Process, post: Post, touched: Option<Instant>) {
        let (new_tab, replace) = (post.new_tab, post.replace);
        let may = |judge: std::sync::Arc<Judge>| if new_tab { judge.may_open_tabs() } else { judge.may_leave_page(true) };
        if touched.is_some() && process.documents.get(post.by).is_some_and(may) {
            if let Some(mut to) = process.posted(post) {
                to.touched = touched;
                self.out.push(Update::Navigate { to, new_tab, replace });
            }
        }
    }

    /// Adds what is drawn over the frames to what is over the page, each only where its
    /// frame is seen.
    pub(super) fn mark(&self, over: &mut Overlay) {
        self.mark_found(over);
        let rect = |[x, y, width, height]: [f32; 4]| Rect::new(x, y, width, height);
        for (number, frame) in self.frames.iter().filter(|(_, f)| f.open && f.shown) {
            // A transformed frame paints them in its own picture.
            let Some(nest::Whole { area, turn: None, clip }) = self.whole(*number) else { continue };
            let clip = rect(clip);
            let bars = frame.marks.bars.iter().map(|b| Bar { fixed: false, ..*b }.moved(area[0], area[1]).clipped(&clip));
            over.bars.extend(bars.filter(|b| b.clip.width > 0.0 && b.clip.height > 0.0));
            let players = frame.marks.players.iter().map(|p| PlayerControls::of(p.rect, false, p.now()).moved(area[0], area[1]));
            over.players.extend(players.filter(|p| p.is_within(&clip)));
        }
    }

    /// Gives files that the user has chosen to the process that has asked for them, if it
    /// is one of far frames.
    pub(super) fn hand(&mut self, ask: u64, paths: &[std::path::PathBuf]) -> bool {
        for process in self.sites.iter_mut().filter_map(|s| s.process.as_mut()) {
            if let Some((about, deed)) = process.hand(ask, paths) {
                // One that does not read gets nothing.
                let _ = process.send(about, Down::Deed(deed));
                return true;
            }
        }
        false
    }
}
