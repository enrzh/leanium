//! Elements that fill the screen (Fullscreen API).
//!
//! Nothing is done until the browser agrees:
//!
//! 1. Script asks, see [`View::wish`]. The rules for the document are checked
//!    there, and the last click is used up.
//! 2. The session asks the browser with [`Update::Fullscreen`]. From a frame
//!    this goes through all documents around it, and each checks for itself.
//! 3. The browser answers each question, and only then the element is put on
//!    the stack of its document, and the frames around it on those of theirs.
//!
//! The numbers of the questions tell the answers apart, so one that comes too
//! late means nothing. The browser can end it at any time without asking.

use std::sync::atomic::{AtomicU64, Ordering};

use lean_dom::{Document, NodeId};
use lean_ipc::far_frame::Screen as Said;
use lean_ipc::frame_want::UNKNOWN;
use lean_js::TopLayerKind;
use lean_style::ElementState;

use super::view::View;
use super::{Command, PageSession, Update};
use crate::frames::Order;
use crate::script_host::raised;

/// The numbers of questions; no two in the process have the same.
static ASKS: AtomicU64 = AtomicU64::new(1);

/// A document that wants to fill the screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FullscreenAsk {
    /// To tell questions apart.
    pub number: u64,
    /// Who asks.
    pub name: FullscreenName,
    /// The number by which the browser knows that document, in a page process.
    pub by: Option<u32>,
}

impl FullscreenAsk {
    /// For the document in a frame that another process has. The browser has the name.
    pub(crate) fn far(number: u64) -> FullscreenAsk {
        FullscreenAsk { number, name: FullscreenName::of(Vec::new()), by: None }
    }
}

/// How [`Update::Fullscreen`] is told to the browser by a page process.
pub fn told(ask: Option<&FullscreenAsk>) -> Said {
    ask.map_or(Said::Left, |ask| Said::Ask(ask.number, ask.by.unwrap_or(UNKNOWN)))
}

/// Who fills the screen. Each is a host in ASCII, or a few words for a document
/// without one; they do not come from the page.
///
/// Every document can cover the frames in it, so nothing is shown under the name
/// of the one that has asked alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FullscreenName {
    /// The page.
    pub page: String,
    /// The outermost document on the way to the one that has asked, that one
    /// included, that is of somebody else than the page.
    pub frame: Option<String>,
    /// The one that has asked, which may be either of these.
    pub asker: String,
}

impl FullscreenName {
    /// By the names of the document that asks and of all around it, the innermost first.
    pub(crate) fn of(names: Vec<String>) -> FullscreenName {
        let mut names = names.into_iter();
        let asker = FullscreenName::new(names.next().unwrap_or_default());
        names.fold(asker, FullscreenName::within)
    }

    fn new(page: String) -> FullscreenName {
        FullscreenName { asker: page.clone(), page, frame: None }
    }

    /// The same as seen from the document around the first one.
    fn within(self, page: String) -> FullscreenName {
        let frame = if self.page == page { self.frame } else { Some(self.page) };
        FullscreenName { page, frame, asker: self.asker }
    }
}

/// What the browser says to that.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FullscreenAnswer {
    /// The document with this question fills the window now.
    Granted(u64),
    /// It does not.
    Refused(u64),
    /// Nothing does any more.
    Left,
}

impl From<FullscreenAnswer> for Said {
    fn from(answer: FullscreenAnswer) -> Said {
        match answer {
            FullscreenAnswer::Granted(number) => Said::Granted(number),
            FullscreenAnswer::Refused(number) => Said::Refused(number),
            FullscreenAnswer::Left => Said::Left,
        }
    }
}

impl FullscreenAnswer {
    /// What the browser has said to a page process. A question is none.
    pub fn of(said: Said) -> Option<FullscreenAnswer> {
        Some(match said {
            Said::Granted(number) => FullscreenAnswer::Granted(number),
            Said::Refused(number) => FullscreenAnswer::Refused(number),
            Said::Left => FullscreenAnswer::Left,
            Said::Ask(..) => return None,
        })
    }
}

/// Who waits for the answer.
#[derive(Clone, Debug)]
struct Asked {
    number: u64,
    name: FullscreenName,
    by: Option<u32>,
    node: NodeId,
    /// `node` is a frame, and the document in it with this number has asked.
    frame: Option<u64>,
}

/// An element that fills the screen, or did before the one above it.
#[derive(Clone, Debug)]
struct Filler {
    node: NodeId,
    /// The document in the frame that has asked, as in [`Asked`]. If another one
    /// is there, it is over.
    frame: Option<u64>,
    /// Whose document it is, seen from this one.
    name: FullscreenName,
    /// How many of `Screen::top` lie below it.
    below: usize,
}

#[derive(Default)]
pub(crate) struct Screen {
    /// The dialogs and popovers of script, the topmost last.
    top: Vec<(NodeId, ElementState)>,
    /// The last one is `document.fullscreenElement`.
    stack: Vec<Filler>,
    /// Shadow hosts around these.
    hosts: Vec<NodeId>,
    asked: Option<Asked>,
    /// Script wants this one to be next.
    enter: Option<NodeId>,
    /// How often script wants to leave.
    leaves: usize,
    /// The browser was asked, and does not know yet that nothing came of it.
    up: bool,
    /// The name that the browser shows, if that is known.
    told: Option<FullscreenName>,
}

impl Screen {
    fn is_idle(&self) -> bool {
        self.stack.is_empty() && self.asked.is_none() && self.enter.is_none() && !self.up
    }

    fn element(&self) -> Option<NodeId> {
        self.stack.last().map(|f| f.node)
    }

    /// Script has another top layer. What was below the elements stays there.
    fn set_top(&mut self, top: Vec<(NodeId, ElementState)>) {
        for f in &mut self.stack {
            let mut old = self.top[..f.below].iter();
            f.below = top.iter().take_while(|t| old.any(|o| o.0 == t.0)).count();
        }
        self.top = top;
    }

    /// The top layer with both.
    fn layer(&self) -> Vec<(NodeId, ElementState)> {
        let mut all = Vec::with_capacity(self.top.len() + self.stack.len());
        let mut done = 0;
        for f in &self.stack {
            let upto = f.below.max(done);
            all.extend_from_slice(&self.top[done..upto]);
            all.push((f.node, ElementState::FULLSCREEN));
            done = upto;
        }
        all.extend_from_slice(&self.top[done..]);
        all
    }
}

impl View {
    /// Dialogs and popovers have changed.
    pub(super) fn set_raised(&mut self, doc: &Document, top: &[(NodeId, TopLayerKind)]) {
        self.screen.set_top(raised(top));
        self.relayer(doc);
    }

    /// Script wants an element to fill the screen, which it may, or to leave.
    /// Returns whether something will come of it.
    pub(super) fn wish(&mut self, element: Option<NodeId>) -> bool {
        let s = &mut self.screen;
        match element {
            // One at a time, so that nobody has to guess what an answer is for.
            Some(_) if s.asked.is_some() || s.enter.is_some() => false,
            Some(_) => {
                s.enter = element;
                true
            }
            None => {
                let more = s.leaves < s.stack.len();
                s.leaves += usize::from(more);
                more
            }
        }
    }

    /// Tells the styles what lies on top.
    fn relayer(&mut self, doc: &Document) {
        let mut changes = self.states.set_top_layer(&self.screen.layer());
        // A shadow host is `:fullscreen` for what is in it, but stays in place.
        let around = |f: &Filler| std::iter::successors(host_of(doc, f.node), |h| host_of(doc, *h));
        let mut hosts: Vec<NodeId> = self.screen.stack.iter().flat_map(around).collect();
        hosts.retain(|h| self.screen.stack.iter().all(|f| f.node != *h));
        let gone = std::mem::take(&mut self.screen.hosts);
        let on = |n| hosts.contains(&n) || self.screen.stack.iter().any(|f| f.node == n);
        let gone: Vec<NodeId> = gone.into_iter().filter(|&n| !on(n)).collect();
        for (node, on) in gone.into_iter().map(|n| (n, false)).chain(hosts.iter().map(|&n| (n, true))) {
            let state = self.states.get(node).with(ElementState::FULLSCREEN, on);
            changes.extend(self.states.set(node, state));
        }
        self.screen.hosts = hosts;
        self.tell_states(changes);
    }
}

fn host_of(doc: &Document, node: NodeId) -> Option<NodeId> {
    doc.shadow_host(doc.containing_shadow_root(node)?)
}

impl PageSession<'_> {
    /// Does what script wants, and looks whether what fills the screen is still
    /// there.
    pub(super) fn follow_screen(&mut self) {
        if self.view.borrow().screen.is_idle() {
            return;
        }
        // An element that was taken out and put back since the last look stays.
        let stack: Vec<(NodeId, Option<u64>)> = self.view.borrow().screen.stack.iter().map(|f| (f.node, f.frame)).collect();
        let lost: Vec<NodeId> = stack.into_iter().filter(|&(n, frame)| !self.is_there(n, frame)).map(|f| f.0).collect();
        let (leaves, enter) = {
            let s = &mut self.view.borrow_mut().screen;
            (std::mem::take(&mut s.leaves), s.enter.take())
        };
        if !lost.is_empty() || leaves > 0 {
            self.take_off(|stack| {
                stack.retain(|f| !lost.contains(&f.node));
                stack.truncate(stack.len().saturating_sub(leaves));
            }, leaves > 0);
        }
        if let Some(node) = enter {
            let number = ASKS.fetch_add(1, Ordering::Relaxed);
            let name = FullscreenName::new(self.security.name());
            let by = self.security.document_number();
            self.ask_screen(Asked { number, name, by, node, frame: None });
        }
        self.settle_screen();
    }

    /// Whether an element is in the document, and still shows the document that
    /// has asked if it is a frame.
    pub(super) fn is_there(&self, node: NodeId, frame: Option<u64>) -> bool {
        let same = frame.is_none() || self.services.borrow().frames.document(node) == frame;
        same && self.engine.doc(|d| d.is_connected(node))
    }

    fn ask_screen(&mut self, asked: Asked) {
        let ask = FullscreenAsk { number: asked.number, name: asked.name.clone(), by: asked.by };
        let s = &mut self.view.borrow_mut().screen;
        s.asked = Some(asked);
        s.up = true;
        self.updates.push(Update::Fullscreen(Some(ask)));
    }

    /// The browser need not wait any more if nothing is left here, and shows the
    /// right name if something is.
    fn settle_screen(&mut self) {
        let s = &mut self.view.borrow_mut().screen;
        if let Some(name) = s.stack.last().map(|f| &f.name).filter(|n| s.told.as_ref() != Some(*n)).cloned() {
            s.told = Some(name.clone());
            self.updates.push(Update::FullscreenName(name));
        }
        if s.up && s.stack.is_empty() && s.asked.is_none() && s.enter.is_none() {
            s.up = false;
            self.updates.push(Update::Fullscreen(None));
        }
    }

    /// Takes elements off the stack, and tells frames among them and script.
    /// `always` is for somebody who waits for an answer.
    fn take_off(&mut self, change: impl FnOnce(&mut Vec<Filler>), always: bool) {
        let (old, off) = {
            let s = &mut self.view.borrow_mut().screen;
            let (old, before) = (s.element(), s.stack.clone());
            change(&mut s.stack);
            let off: Vec<NodeId> = before.iter().map(|f| f.node).filter(|n| s.stack.iter().all(|f| f.node != *n)).collect();
            (old, off)
        };
        for node in off {
            if self.frame(node).is_some() {
                self.order(node, Order::Command(Command::Fullscreen(FullscreenAnswer::Left)));
            }
        }
        self.relayer();
        if always || self.view.borrow().screen.element() != old {
            self.tell_screen();
        }
    }

    /// Also for a page without script, where nobody else looks for changes.
    fn relayer(&mut self) {
        self.engine.doc(|d| self.view.borrow_mut().relayer(d));
        self.pending.changes.append(&mut self.view.borrow_mut().states_told);
    }

    /// Script learns what fills the screen now.
    fn tell_screen(&mut self) {
        let now = self.view.borrow().screen.element();
        self.stir(|js| js.fullscreen_changed(now));
    }

    /// The browser, or the document around, has decided.
    pub(super) fn answer_screen(&mut self, answer: FullscreenAnswer) {
        let asked = match answer {
            FullscreenAnswer::Left => {
                // Whoever has ended it knows.
                {
                    let s = &mut self.view.borrow_mut().screen;
                    s.up &= s.asked.is_some();
                }
                self.take_off(Vec::clear, false);
                return;
            }
            FullscreenAnswer::Granted(n) | FullscreenAnswer::Refused(n) => {
                self.view.borrow_mut().screen.asked.take_if(|a| a.number == n)
            }
        };
        let granted = matches!(answer, FullscreenAnswer::Granted(_));
        if granted {
            // Whatever comes of it, that is what it shows now.
            self.view.borrow_mut().screen.told = asked.as_ref().map(|a| a.name.clone());
        }
        if let Some(Asked { number, name, node, frame, .. }) = asked {
            // Much may have happened since the question.
            let fills = granted && self.is_there(node, frame) && self.security.allows_fullscreen();
            if fills {
                {
                    let s = &mut self.view.borrow_mut().screen;
                    s.stack.retain(|f| f.node != node);
                    let below = s.top.len();
                    s.stack.push(Filler { node, frame, name, below });
                }
                self.relayer();
            }
            if frame.is_some() {
                let answer = if fills { answer } else { FullscreenAnswer::Refused(number) };
                self.order(node, Order::Command(Command::Fullscreen(answer)));
            }
            if fills || frame.is_none() {
                self.tell_screen();
            }
        }
        self.settle_screen();
    }

    /// The document in a frame wants to fill the screen, or does not any more.
    pub(super) fn frame_screen(&mut self, node: NodeId, document: u64, ask: Option<FullscreenAsk>) {
        let Some(ask) = ask else {
            let of = Some(document);
            self.view.borrow_mut().screen.asked.take_if(|a| a.frame == of && a.node == node);
            if self.view.borrow().screen.stack.iter().any(|f| f.node == node && f.frame == of) {
                self.take_off(|stack| stack.retain(|f| f.node != node), false);
            }
            return self.settle_screen();
        };
        let busy = {
            let s = &self.view.borrow().screen;
            s.asked.is_some() || s.enter.is_some()
        };
        if busy || !self.security.allows_fullscreen() {
            let no = FullscreenAnswer::Refused(ask.number);
            return self.order(node, Order::Command(Command::Fullscreen(no)));
        }
        self.ask_screen(Asked { number: ask.number, name: ask.name.within(self.security.name()), by: ask.by, node, frame: Some(document) });
    }

    /// Another document in the frame than before fills the screen.
    pub(super) fn frame_screen_name(&mut self, node: NodeId, name: FullscreenName) {
        if let Some(f) = self.view.borrow_mut().screen.stack.iter_mut().find(|f| f.node == node) {
            f.name = name.within(self.security.name());
        }
        self.settle_screen();
    }

    /// The document is about to be left. Nothing of it fills the screen from now
    /// on, and an answer that is still on its way comes too late.
    pub(crate) fn leave_screen(&mut self) {
        let asked = self.view.borrow().screen.asked.as_ref().map(|a| a.number);
        if let Some(number) = asked {
            self.answer_screen(FullscreenAnswer::Refused(number));
        }
        self.answer_screen(FullscreenAnswer::Left);
    }

    /// Whether an element fills the screen.
    pub fn fills_screen(&self) -> bool {
        self.view.borrow().screen.element().is_some()
    }

    /// Whether the browser has to be told when this document ends.
    pub(crate) fn has_screen(&self) -> bool {
        self.view.borrow().screen.up
    }
}

#[cfg(test)]
mod tests {
    use super::FullscreenName;

    /// From the outermost document to the one that asks.
    fn named(chain: &[&str]) -> String {
        let (asker, around) = chain.split_last().unwrap();
        let name = around.iter().rev().fold(FullscreenName::new((*asker).into()), |n, page| n.within((*page).into()));
        let mut all: Vec<String> = [Some(name.page), name.frame, Some(name.asker)].into_iter().flatten().collect();
        if all[..all.len() - 1].contains(&all[all.len() - 1]) {
            all.pop();
        }
        all.join(" ")
    }

    #[test]
    fn who_can_cover_the_one_that_asks_is_named() {
        for (chain, want) in [
            (&["a"][..], "a"),
            (&["a", "a"], "a"),
            (&["a", "b"], "a b"),
            (&["a", "a", "b"], "a b"),
            (&["a", "b", "b"], "a b"),
            (&["a", "b", "a"], "a b"),
            (&["a", "b", "c"], "a b c"),
            (&["a", "a", "b", "c"], "a b c"),
            (&["a", "b", "c", "b"], "a b"),
            (&["a", "b", "c", "d"], "a b d"),
            (&["a", "b", "a", "b", "a"], "a b"),
        ] {
            assert_eq!(named(chain), want, "{chain:?}");
        }
        let all = FullscreenName::of(["c", "b", "b", "a"].map(String::from).into());
        assert_eq!((all.page.as_str(), all.frame.as_deref(), all.asker.as_str()), ("a", Some("b"), "c"));
    }
}
