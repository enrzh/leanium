//! What fills the screen: the page, or a far frame. Script asks in its process; the browser
//! gives the question a number of its own, and all that is asked counts only by what is known
//! here:
//!
//! * the user has just pressed something in that frame. The press is used up;
//! * every frame around the document lets it, up to the page, and so do the documents that
//!   these are in: that is judged by the browser when it has them, see
//!   `lean_shell::security`;
//! * the name in the notice is that of the document that the browser gave out, and of those
//!   that it put around it;
//! * each process around the frame has to make the frame as large as its own part, so it is
//!   asked next, from the inside to the page. If one does not agree, or nobody answers in
//!   time, nothing fills the screen. Then the window decides, as for any page.
//!
//! The end needs nobody's word. Esc is a key of the window, which tells the processes
//! afterwards. If a frame that fills the screen goes away, or its process ends, the browser
//! ends it.
//!
//! Boxes that stay in place are painted at the top of the page in a page process, so that is
//! where the page is scrolled to meanwhile.

use lean_ipc::far_frame::Screen;
use lean_ipc::frame_want::UNKNOWN;
use lean_shell::session::{FullscreenAnswer, FullscreenAsk, FullscreenName};

use super::*;

/// The numbers of the questions here begin above those of all processes.
const OWN: u64 = 1 << 32;

/// A question that is under way.
struct Call {
    number: u64,
    since: Instant,
    /// Who has asked so far, the innermost first, and the number that each knows it by.
    /// `None` is the page.
    by: Vec<(Option<u32>, u64)>,
    name: FullscreenName,
    /// The window has it.
    asked: bool,
}

impl Call {
    fn is_by(&self, who: Option<u32>) -> bool {
        self.by.iter().any(|b| b.0 == who)
    }

    fn is_late(&self) -> bool {
        !self.asked && self.since.elapsed() >= ACTIVATION
    }
}

/// What fills the screen, maybe with another one in it.
struct Filler {
    number: u64,
    /// The frames that do, the innermost first. All are in the page, which does as well.
    frames: Vec<u32>,
    name: FullscreenName,
}

#[derive(Default)]
pub(super) struct Screens {
    last: u64,
    call: Option<Call>,
    full: Vec<Filler>,
    /// Where the page was scrolled to before.
    before: Option<(f32, f32)>,
}

impl Far {
    /// To the process of a frame about the frame, or to that of the page.
    fn tell_screen(&self, who: Option<u32>, said: Screen) {
        match who {
            Some(number) => self.say_to(number, Word::Screen(said)),
            None => self.say_holder(None, 0, Word::Screen(said)),
        }
    }

    /// Takes in what a process says of a frame of its own, or that of the page with `None`.
    /// `touched` is when the user has last pressed something in the page.
    pub(in crate::page::remote) fn screen(&mut self, who: Option<u32>, said: Screen, touched: &mut Option<Instant>) {
        match said {
            Screen::Ask(number, by) => {
                let next = self.screens.call.as_ref().filter(|c| c.number == number && !c.asked);
                let last = next.and_then(|c| c.by.last()?.0);
                if last.is_some_and(|last| self.frames.contains_key(&last) && self.parent(last) == who) {
                    if let Some(call) = &mut self.screens.call {
                        call.by.push((who, number));
                    }
                    return self.ask_around();
                }
                if !self.begin_screen(who, number, by, touched) {
                    self.tell_screen(who, Screen::Refused(number));
                }
            }
            Screen::Left => self.end_screen(who, true),
            // Only the browser says these.
            Screen::Granted(_) | Screen::Refused(_) => {}
        }
    }

    /// Takes in what the process with the stand-in of a frame says of that.
    pub(super) fn screen_around(&mut self, number: u32, said: Screen) {
        match said {
            Screen::Refused(asked) => {
                if self.screens.call.take_if(|c| c.number == asked && c.is_by(Some(number))).map(|c| self.refuse(&c)).is_none()
                    && self.screens.full.iter().any(|f| f.number == asked && f.frames.contains(&number))
                {
                    self.end_screen(Some(number), false);
                }
            }
            Screen::Left => self.end_screen(Some(number), false),
            // That it is so is told by the browser. And nobody asks that way.
            Screen::Granted(_) | Screen::Ask(..) => {}
        }
    }

    /// Whether a new question is one.
    fn begin_screen(&mut self, who: Option<u32>, number: u64, by: u32, touched: &mut Option<Instant>) -> bool {
        if self.screens.call.as_ref().is_some_and(|c| !c.is_late()) {
            return false;
        }
        let (judge, pressed) = match who {
            None => (self.home.get(by), touched),
            Some(number) => {
                let Some(frame) = self.frames.get_mut(&number).filter(|f| f.open) else { return false };
                let documents = self.sites.iter().find(|s| Some(s.number) == frame.site).map(|s| &s.documents);
                (documents.and_then(|d| d.get_in(frame.room, by)), &mut frame.pressed)
            }
        };
        let Some(judge) = judge.filter(|j| j.may_fill()) else { return false };
        if pressed.take().is_none_or(|at| at.elapsed() >= ACTIVATION) {
            return false;
        }
        self.drop_call();
        self.screens.last = self.screens.last.saturating_add(1);
        let own = OWN.saturating_add(self.screens.last);
        self.screens.call = Some(Call { number: own, since: Instant::now(), by: vec![(who, number)], name: judge.filler(), asked: false });
        self.ask_around();
        true
    }

    /// Asks what is around those that have asked: a process, or the window at last.
    fn ask_around(&mut self) {
        let Some(call) = &mut self.screens.call else { return };
        match call.by.last().and_then(|b| b.0) {
            None => {
                call.asked = true;
                self.out.push(Update::Fullscreen(Some(FullscreenAsk { number: call.number, name: call.name.clone(), by: None })));
            }
            Some(number) => {
                let ask = Screen::Ask(call.number, UNKNOWN);
                self.say_up(number, Word::Screen(ask));
            }
        }
    }

    fn refuse(&self, call: &Call) {
        call.by.iter().for_each(|(who, number)| self.tell_screen(*who, Screen::Refused(*number)));
    }

    fn drop_call(&mut self) {
        if let Some(call) = self.screens.call.take() {
            self.refuse(&call);
        }
    }

    /// A question that a process around it does not answer is over.
    pub(super) fn follow_screen(&mut self) {
        if self.screens.call.as_ref().is_some_and(Call::is_late) {
            self.drop_call();
        }
    }

    /// The window has decided, or the user has left.
    pub(in crate::page::remote) fn answer_screen(&mut self, answer: FullscreenAnswer) {
        let granted = matches!(answer, FullscreenAnswer::Granted(_));
        match answer {
            FullscreenAnswer::Left => {
                self.drop_call();
                self.tell_screen(None, Screen::Left);
                let frames: BTreeSet<u32> = self.screens.full.drain(..).flat_map(|f| f.frames).collect();
                frames.into_iter().for_each(|n| self.tell_screen(Some(n), Screen::Left));
                self.scroll_back();
            }
            FullscreenAnswer::Granted(n) | FullscreenAnswer::Refused(n) => {
                let Some(call) = self.screens.call.take_if(|c| c.asked && c.number == n) else {
                    // Whoever that was for is gone.
                    if granted && self.screens.full.is_empty() {
                        self.out.push(Update::Fullscreen(None));
                    }
                    return;
                };
                if !granted {
                    return self.refuse(&call);
                }
                call.by.iter().for_each(|(who, number)| self.tell_screen(*who, Screen::Granted(*number)));
                let frames: Vec<u32> = call.by.iter().filter_map(|b| b.0).collect();
                if self.screens.full.is_empty() {
                    self.screens.before = Some(self.scroll);
                    if self.scroll != (0.0, 0.0) {
                        self.out.push(Update::ScrollTo(0.0, 0.0));
                    }
                }
                self.screens.full.retain(|f| f.frames != frames);
                self.screens.full.push(Filler { number: n, frames, name: call.name });
            }
        }
    }

    fn scroll_back(&mut self) {
        if let Some((x, y)) = self.screens.before.take().filter(|at| *at != (0.0, 0.0)) {
            self.out.push(Update::ScrollTo(x, y));
        }
    }

    /// Nothing in the frame fills the screen any more, or nothing in all of the page: all
    /// in it hear of that. So does what is around the frame if the word comes from the
    /// inside, and else the frame.
    pub(super) fn end_screen(&mut self, who: Option<u32>, from_inside: bool) {
        if let Some(call) = self.screens.call.take_if(|c| c.is_by(who)) {
            self.refuse(&call);
        }
        if let Some(number) = who.filter(|_| from_inside) {
            // Also if the frame is in no list any more: one in it may have ended it, and
            // this goes from each process to the next one.
            self.say_up(number, Word::Screen(Screen::Left));
        }
        let is_over = |f: &Filler| who.is_none_or(|w| f.frames.contains(&w));
        let (over, rest): (Vec<Filler>, Vec<Filler>) = self.screens.full.drain(..).partition(is_over);
        self.screens.full = rest;
        if over.is_empty() {
            return;
        }
        let inner: BTreeSet<u32> = over.iter().flat_map(|f| f.frames.iter().copied().take_while(|n| Some(*n) != who)).collect();
        inner.into_iter().for_each(|n| self.tell_screen(Some(n), Screen::Left));
        if who.is_some() && !from_inside {
            self.tell_screen(who, Screen::Left);
        }
        match self.screens.full.last() {
            Some(filler) => self.out.push(Update::FullscreenName(filler.name.clone())),
            None => {
                self.out.push(Update::Fullscreen(None));
                self.scroll_back();
            }
        }
    }
}
