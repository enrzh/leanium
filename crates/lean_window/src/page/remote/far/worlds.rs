//! Extensions in far frames, and in the frames of their processes: whom they are, and who speaks.

use lean_ipc::act::Act;
use lean_ipc::far_frame::{block, Word};
use lean_shell::security::Documents;
use lean_shell::session::{FrameSaid, Update};

use super::Far;

/// Numbers from here on are not of the process of the page: `lean_ipc::far_frame::block`.
const NOT_NEAR: u32 = 1 << 30;

fn is_in(room: u32, frame: u32) -> bool {
    block(room).is_some_and(|b| b.contains(&frame))
}

impl Far {
    /// Whether the document of this frame is not in the process of the page.
    pub(in crate::page::remote) fn is_far(&self, frame: u32) -> bool {
        frame >= NOT_NEAR || self.frames.values().any(|f| f.open && f.me == Some(frame))
    }

    /// Passes on what is for an extension in such a frame. False if it is for the page.
    pub(in crate::page::remote) fn tell_world(&mut self, frame: u32, text: &str) -> bool {
        if !self.is_far(frame) {
            return false;
        }
        let found = self.frames.iter().find(|(_, f)| f.open && (f.me == Some(frame) || is_in(f.room, frame))).map(|(n, f)| (*n, f.me == Some(frame)));
        match found {
            // The process knows it by the same number.
            Some((number, _)) => self.say_to(number, Word::Act(0, Act::ExtensionIn { frame, text: text.to_owned() })),
            None => self.out.push(Update::ExtensionIn(Box::new(FrameSaid { frame, gone: true, ..FrameSaid::default() }))),
        }
        true
    }

    /// What such a process says of a frame, if that is its own, and with the address that the
    /// browser has loaded there.
    pub(super) fn world_said(&self, number: u32, documents: &Documents, said: FrameSaid) -> Option<Update> {
        let place = self.frames.get(&number)?;
        if place.me != Some(said.frame) && !is_in(place.room, said.frame) {
            return None;
        }
        let url = if said.gone { String::new() } else { documents.get_in(place.room, said.document)?.url().to_owned() };
        Some(Update::ExtensionIn(Box::new(FrameSaid { url, ..said })))
    }
}
