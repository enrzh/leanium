//! What far frames ask of the user: dialogs, files, and to save something. Lists are
//! with what is said of a frame, as the place matters there.
//!
//! All of that needs a press in a frame of the same process: one that the browser has
//! sent there itself, not long ago. The frames of a process are of one site and could
//! speak for each other, so it does not matter which of them it was. Who asks, and what
//! the sandbox of that document allows, is what the browser knows of it.

use lean_ipc::favor::{Ask, Deed, Favor, Reply, Saved};
use lean_shell::download::Save;

use super::*;

impl Far {
    /// A frame of a process in which the user has just pressed something. It is the one
    /// with the document `by` if there are several.
    fn pressed_in(&mut self, site: u32, by: u32) -> Option<&mut Frame> {
        let pressed = self.frames.values_mut().filter(|f| f.open && f.site == Some(site) && f.is_pressed());
        pressed.max_by_key(|f| f.document == by)
    }

    /// Takes in what a process asks for one of its frames, or for a document in one.
    pub(super) fn favor(&mut self, site: u32, process: &mut Process, about: u64, message: Up) -> Result<(), String> {
        match message {
            Up::Ask(question) => {
                // Nobody asks whether a frame may be left.
                if question.ask == Ask::Leave || self.pressed_in(site, question.document).is_none() {
                    return process.send(0, Down::Answer(Reply { number: question.number, ..Reply::default() }));
                }
                process.consent(question)
            }
            Up::Saved(saved) => {
                if let Saved::Head { by, .. } | Saved::Lost { by, .. } = &saved {
                    process.desk.press = self.pressed_in(site, *by).and_then(|f| f.pressed.take());
                }
                process.desk.save(saved)
            }
            Up::Favor(Favor::Save { url, name, by }) => {
                let Some(mut to) = process.documents.get(by).and_then(|who| who.download(&url, name)) else { return Ok(()) };
                if let Some(frame) = self.pressed_in(site, by) {
                    to.touched = frame.pressed.take();
                    self.out.push(Update::Save(Save::Fetch(to)));
                }
                Ok(())
            }
            Up::Favor(Favor::Files { ask, multiple }) => {
                let by = u32::try_from(about).ok().and_then(|room| self.find(site, room));
                let by = by.and_then(|n| self.frames.get(&n)).map_or(0, |f| f.document);
                match self.pressed_in(site, by) {
                    Some(frame) => {
                        frame.pressed = None;
                        self.out.push(process.ask_files(about, ask, multiple));
                        Ok(())
                    }
                    None => process.send(about, Down::Deed(Deed::Files { ask, files: Vec::new() })),
                }
            }
            _ => Err("it speaks like a page".into()),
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
