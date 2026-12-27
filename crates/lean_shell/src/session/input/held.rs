//! The pointer that a page holds (Pointer Lock): it stays where it is and out of sight, and all
//! that the mouse does is for one element, which hears how far it was moved.
//!
//! The browser decides, see [`PermissionAsk::Pointer`]: script asks after a click, the first
//! answer says that it holds, and the next one that it is over. Script can end it too.

use lean_js::{PermissionAsk, PointerAction, POINTER_HELD};

use super::*;
use crate::security::WantsPermission;

#[derive(Default)]
pub(in crate::session) struct Hold {
    /// The number of the question and the element, until the answer comes.
    asked: Option<(u32, NodeId)>,
    now: Option<(u32, NodeId)>,
}

impl PageSession<'_> {
    /// Looks whether a wish is about the pointer.
    pub(in crate::session) fn note_pointer(&mut self, wish: &WantsPermission) {
        let PermissionAsk::Pointer(element) = wish.ask else { return };
        let hold = &mut self.input.hold;
        match element {
            Some(element) => hold.asked = Some((wish.number, element)),
            None => {
                hold.now.take_if(|now| now.0 == wish.number);
            }
        }
    }

    /// The browser has answered a wish: the pointer is held from now on, or not any more.
    pub(in crate::session) fn hold_pointer(&mut self, number: u32, answer: Option<&str>) {
        let hold = &mut self.input.hold;
        let asked = hold.asked.take_if(|asked| asked.0 == number);
        if answer == Some(POINTER_HELD) {
            if let Some(asked) = asked {
                hold.now = Some(asked);
                // What was being selected or dragged with the click is not any more.
                (self.input.selecting, self.input.selecting_page, self.input.pull) = (false, false, None);
            }
        } else {
            hold.now.take_if(|now| now.0 == number);
        }
    }

    /// What the mouse does while the pointer is held. False if it is not.
    pub(super) fn mouse_held(&mut self, kind: MouseKind, by: (f32, f32), mods: Mods) -> bool {
        let Some((number, element)) = self.input.hold.now else {
            // One that was on its way when it ended is for nobody.
            return matches!(kind, MouseKind::Push);
        };
        if !self.engine.doc(|d| connected(d, element)) {
            self.input.hold.now = None;
            let origin = self.security.origin().to_string();
            self.updates.push(Update::Permission(Box::new(WantsPermission { number, origin, ask: PermissionAsk::Pointer(None) })));
            self.stir(|js| js.permission_answered(number, None));
            return matches!(kind, MouseKind::Push);
        }
        self.input.movement = (0.0, 0.0);
        match kind {
            MouseKind::Push => {
                let sound = |v: f32| if v.is_finite() { v } else { 0.0 };
                self.input.movement = (sound(by.0), sound(by.1));
                self.point(PointerAction::Move, Some(element), -1, mods);
                self.input.movement = (0.0, 0.0);
            }
            MouseKind::Down(button) => {
                self.input.buttons |= [1, 4, 2].get(button as usize).copied().unwrap_or(0);
                self.input.clicks = 1;
                self.input.pressed = Some((element, button));
                self.point(PointerAction::Down, Some(element), button.into(), mods);
            }
            MouseKind::Up(button) => self.released(Some(element), button, mods),
            // It is where it was.
            MouseKind::Move | MouseKind::Leave => {}
        }
        true
    }
}
