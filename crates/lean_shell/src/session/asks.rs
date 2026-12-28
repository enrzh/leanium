//! What documents in frames would like of the user: to keep the screen on, and to know where he
//! is. See `security::permissions`.
//!
//! Each document around a frame passes that on in its own name, under a number of its own, and
//! the answer back. A document that is gone keeps nothing on, and hears nothing: the next one in
//! the frame may have the same numbers.

use lean_dom::NodeId;
use lean_js::PermissionAsk;

use super::{Command, PageSession, Update};
use crate::frames::Order;
use crate::security::WantsPermission;

/// From here on numbers are for frames. Script counts from 1.
const FRAMES: u32 = 1 << 30;
/// Most that wait at once, or last.
const MOST: usize = 64;

struct Asked {
    /// What the browser knows it by.
    own: u32,
    /// Who has asked, and the number there.
    node: NodeId,
    document: u64,
    number: u32,
    /// Cancel outstanding operations if the frame disappears.
    cancel: Option<PermissionAsk>,
}

#[derive(Default)]
pub(super) struct Asks {
    all: Vec<Asked>,
    last: u32,
}

impl PageSession<'_> {
    /// A document in a frame wants something.
    pub(super) fn frame_asks(&mut self, node: NodeId, document: u64, wish: WantsPermission) {
        let WantsPermission { number, ask, origin: caller } = wish;
        let key = matches!(ask, PermissionAsk::SecurityKey { .. });
        // The child's host has already checked its inherited policy.
        let origin = self.security.asks_as(&ask).map(|top| if key { caller } else { top });
        if ask == PermissionAsk::StayAwake(false) || matches!(ask, PermissionAsk::SecurityKey { options: None, .. }) {
            let held = self.input.asks.all.iter().position(|a| a.cancel.as_ref() == Some(&ask) && (a.node, a.document, a.number) == (node, document, number));
            if let Some(held) = held.map(|at| self.input.asks.all.remove(at)) {
                self.pass_ask(held.own, origin, ask);
            }
            return;
        }
        let cancel = match &ask {
            PermissionAsk::StayAwake(true) => Some(PermissionAsk::StayAwake(false)),
            PermissionAsk::SecurityKey { by, cross, .. } => Some(PermissionAsk::SecurityKey { by: *by, cross: *cross, create: false, options: None }),
            _ => None,
        };
        let may = (cancel.is_some() || ask == PermissionAsk::Place) && origin.is_some() && self.input.asks.all.len() < MOST && self.is_there(node, Some(document));
        if !may {
            return self.order(node, Order::Command(Command::Permission { number, answer: None }));
        }
        let asks = &mut self.input.asks;
        asks.last = (asks.last + 1) % FRAMES;
        let own = FRAMES | asks.last;
        asks.all.push(Asked { own, node, document, number, cancel });
        self.pass_ask(own, origin, ask);
    }

    fn pass_ask(&mut self, number: u32, origin: Option<String>, ask: PermissionAsk) {
        let origin = origin.unwrap_or_default();
        self.updates.push(Update::Permission(Box::new(WantsPermission { number, origin, ask })));
    }

    /// Passes an answer on if it is for a frame. Returns whether it is.
    pub(super) fn answer_frame(&mut self, number: u32, answer: &Option<String>) -> bool {
        if number < FRAMES {
            return false;
        }
        let asks = &mut self.input.asks.all;
        if let Some(asked) = asks.iter().position(|a| a.own == number).map(|at| asks.remove(at)) {
            if self.is_there(asked.node, Some(asked.document)) {
                let command = Command::Permission { number: asked.number, answer: answer.clone() };
                self.order(asked.node, Order::Command(command));
            }
        }
        true
    }

    /// Forgets what documents have asked for that are gone.
    pub(super) fn follow_asks(&mut self) {
        if self.input.asks.all.is_empty() {
            return;
        }
        let (stay, gone) = std::mem::take(&mut self.input.asks.all).into_iter().partition(|a: &Asked| self.is_there(a.node, Some(a.document)));
        self.input.asks.all = stay;
        let gone: Vec<Asked> = gone;
        for asked in gone {
            let Some(ask) = asked.cancel else { continue };
            self.pass_ask(asked.own, self.security.asks_as(&ask), ask);
        }
    }
}
