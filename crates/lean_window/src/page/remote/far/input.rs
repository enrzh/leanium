//! Input for far frames. The browser has it first, notes what was where, and gives it to the
//! process of the page. That says of what was for a far frame only the number: the rest is
//! taken from what the browser has noted. The same goes for a far frame and those in it.
//! Keys do not take this way, see `keyboard`.
//!
//! * a press reaches only a frame that was at that point when the user pressed, with the
//!   document that it had then;
//! * the button that comes up belongs to a press by the number of that: only a frame that
//!   was given the press hears of it;
//! * a wheel that a frame cannot use goes back to the process around it, which scrolls what
//!   is around the frame, or says that nothing does.

use super::keyboard::Whose;
use super::*;

/// Most commands that wait behind a key, and most bytes of pasted text among them.
const MAX_WAITING: usize = 1000;
const MAX_PASTED: usize = 4 << 20;

/// A click or a movement of the wheel that a process was sent.
#[derive(Clone)]
pub(super) struct Given {
    number: u64,
    when: Instant,
    command: Command,
    /// Where it was on the page.
    point: (f32, f32),
    /// The frames that were there, and their rooms.
    over: Vec<(u32, u32)>,
    /// For a button that comes up: the number of its press.
    press: Option<u64>,
}

/// Notes what was sent. A press is kept longer than the wheel.
fn keep(all: &mut VecDeque<Given>, given: Given) {
    if all.len() >= RECENT {
        let wheel = all.iter().position(|g| matches!(g.command, Command::Wheel { .. }));
        all.remove(wheel.unwrap_or(0));
    }
    all.push_back(given);
}

fn note<T>(all: &mut VecDeque<T>, new: T) {
    if all.len() >= RECENT {
        all.pop_front();
    }
    all.push_back(new);
}

/// Whether this comes from the keyboard.
pub(in crate::page::remote) fn is_typed(request: Option<&(u64, Request)>) -> bool {
    matches!(request, Some((_, Request::Session(Command::Key { .. } | Command::Paste { .. } | Command::Compose { .. }))))
}

/// Where the first command is that does not have to wait for the keys before it: what is no
/// input, and does not ask for what came of any.
///
/// A new size does not overtake a click, which would be somewhere else then.
pub(in crate::page::remote) fn overtakes(requests: &VecDeque<(u64, Request)>) -> Option<usize> {
    let mut clicked = false;
    requests.iter().position(|(_, request)| match request {
        Request::Session(command) => match command {
            Command::Mouse { kind, .. } => {
                clicked |= matches!(kind, MouseKind::Down(_) | MouseKind::Up(_));
                false
            }
            Command::Resize(_) => !clicked,
            Command::Visible(_) | Command::Covered(_) | Command::DarkMode(_) | Command::ReduceMotion(_) => true,
            Command::Leave | Command::Travel { .. } | Command::Fragment(_) => true,
            Command::Fullscreen(_) | Command::Freeze => true,
            _ => false,
        },
        Request::Part | Request::Freeze(_) | Request::Relieve(_) | Request::Crash => true,
        Request::AgentAction(..) | Request::ReadText(_) | Request::Translate(_) | Request::FindLink(_) => false,
    })
}

/// Whether more waits than there is room for.
pub(in crate::page::remote) fn is_too_much(requests: &VecDeque<(u64, Request)>) -> bool {
    let bytes = |(_, request): &(u64, Request)| match request {
        Request::Session(Command::Key { paste: Some(text), .. } | Command::Compose { text, .. }) => text.len(),
        Request::Session(Command::Paste { text, html, files, .. }) => files.iter().fold(text.len().saturating_add(html.len()), |n, (name, data)| n.saturating_add(name.len()).saturating_add(data.len())),
        _ => 0,
    };
    requests.len() > MAX_WAITING || requests.iter().map(bytes).fold(0, usize::saturating_add) > MAX_PASTED
}

impl Far {
    pub(super) fn parent(&self, number: u32) -> Option<u32> {
        self.frames.get(&number).and_then(|f| f.parent)
    }

    /// The number of the last command, looked at or not.
    fn last_sent(&self) -> u64 {
        self.mailbox.lock().sent
    }

    // ----- the keyboard -----

    /// Until when the next key has to wait.
    pub(in crate::page::remote) fn waits(&self) -> Option<Instant> {
        self.keyboard.waits().map(|since| since + DECIDED)
    }

    /// The keys that wait are lost. `last` is the number of the last command.
    pub(in crate::page::remote) fn give_up_keys(&mut self, last: u64) {
        eprintln!("leanium-window: keys are lost: it takes too long to know what was clicked");
        self.keyboard.give_up(last);
    }

    /// The input of this number has arrived in a frame, or in the page.
    fn settle_keys(&mut self, to: Option<u32>) {
        let last = self.last_sent();
        self.keyboard.settle(to, last);
    }

    /// The same, but the document that it was for is not there any more.
    fn miss(&mut self, to: Option<u32>) {
        let last = self.last_sent();
        self.keyboard.miss(to, last);
    }

    /// The document of a frame goes away, with all that is in it. `to` has the keyboard
    /// then, if it was there.
    pub(super) fn leave(&mut self, number: u32, to: Option<u32>) {
        let gone: Vec<u32> = self.frames.keys().copied().filter(|n| self.is_within(*n, number)).collect();
        let last = self.last_sent();
        self.keyboard.leave(&gone, to, last);
    }

    /// Tab leads into a frame. Returns the number to say so with, or `None` if it does not.
    pub(super) fn enter(&mut self, number: u32, turn: u64) -> Option<u64> {
        let (parent, open) = self.frames.get(&number).map(|f| (f.parent, f.open))?;
        if self.keyboard.is_at(turn, parent) {
            self.lead(number, open);
            return Some(turn);
        }
        // The keyboard is only for those who have it to pass on.
        let may = parent.is_none_or(|p| self.keyboard.focus().is_some_and(|f| self.is_within(f, p)));
        if turn != 0 || !may || !self.keyboard.may_have(number) {
            return None;
        }
        self.keyboard.enter(Some(number));
        Some(0)
    }

    /// The input under way goes on in a frame.
    fn lead(&mut self, number: u32, open: bool) {
        if open {
            self.keyboard.enter(Some(number));
            self.keyboard.goes(Some(number));
        } else {
            self.settle_keys(Some(number));
        }
    }

    /// Script around a frame gives it the keyboard. As for [`enter`](Self::enter).
    ///
    /// A document may do that with the frames in it if the user has the keyboard there. It
    /// may not hand on what was typed into another frame: it can take the keyboard out of
    /// that, but then nobody else gets it before the user presses something.
    pub(super) fn take(&mut self, number: u32, turn: u64) -> Option<u64> {
        let (parent, open) = self.frames.get(&number).map(|f| (f.parent, f.open))?;
        if self.keyboard.is_at(turn, parent) {
            self.lead(number, open);
            return Some(turn);
        }
        if turn != 0 || !self.keyboard.may_give(number, parent) {
            return None;
        }
        self.keyboard.enter(Some(number));
        Some(0)
    }

    /// The document around a frame has taken the keyboard back.
    pub(super) fn blur(&mut self, number: u32) {
        if self.keyboard.focus().is_some_and(|f| self.is_within(f, number)) {
            self.keyboard.take_out(number, self.parent(number));
        }
    }

    /// Tab has led out of a frame.
    pub(super) fn go_out(&mut self, number: u32, turn: u64, back: bool) {
        if self.keyboard.focus() != Some(number) {
            return;
        }
        let parent = self.parent(number);
        let is_known = self.keyboard.is_at(turn, Some(number));
        self.keyboard.enter(parent);
        if is_known {
            self.keyboard.goes(parent);
        }
        self.say_up(number, Word::Out(if is_known { turn } else { 0 }, back));
    }

    /// The process of a frame, or of the page, has kept a press or Tab for itself. With
    /// `stays`, a frame in it still has the keyboard, as before.
    pub(super) fn kept(&mut self, who: Option<u32>, turn: u64, stays: bool) {
        let recent = match who {
            None => Some(&mut self.recent),
            Some(number) => self.frames.get_mut(&number).map(|f| &mut f.recent),
        };
        if let Some(recent) = recent {
            // It cannot be for a frame later on.
            recent.retain(|g| g.number != turn);
        }
        if !self.keyboard.is_at(turn, who) {
            return;
        }
        let inner = |f: &u32| who.is_none_or(|w| *f != w && self.is_within(*f, w));
        let had = self.keyboard.focus().filter(|_| stays).filter(inner);
        self.settle_keys(had.or(who));
    }

    /// Takes what is for a frame and not for the page: the keyboard, if a frame has
    /// it, and what the user has chosen in its list. Returns whether it was. Also takes
    /// keys that are for nobody.
    pub(in crate::page::remote) fn takes(&mut self, turn: u64, command: &Command) -> bool {
        match command {
            Command::Choose(entry) => {
                let Some(number) = self.list.take() else { return false };
                self.out.push(Update::Popup(None));
                self.say_to(number, Word::Choose(entry.and_then(|e| u32::try_from(e).ok())));
                return true;
            }
            Command::Files { ask, paths } => return self.hand(*ask, paths),
            Command::Key { .. } | Command::Paste { .. } | Command::Compose { .. } => {}
            _ => return false,
        }
        let moves = command.moves_keyboard();
        let number = match self.keyboard.whose(turn) {
            Whose::Nobody => return true,
            Whose::Page => {
                if moves && !self.frames.is_empty() {
                    self.keyboard.sent(turn, None, Instant::now());
                }
                return false;
            }
            Whose::Frame(number) => number,
        };
        // While another document is on its way, or none can come.
        let Some(frame) = self.frames.get_mut(&number).filter(|f| f.open) else { return true };
        match command {
            Command::Key { key, mods, down: true, .. } | Command::Paste { key, mods, .. } => {
                if *key != Key::Escape && !key.is_modifier() {
                    (frame.pressed, frame.touched) = (Some(Instant::now()), Some(Instant::now()));
                }
                if is_copy(key, *mods) {
                    frame.copies = true;
                }
                note(&mut frame.keys, (key.clone(), *mods));
            }
            Command::Compose { acts, .. } => {
                frame.touched = Some(Instant::now());
                if *acts {
                    frame.pressed = Some(Instant::now());
                }
            }
            _ => {}
        }
        if moves {
            self.keyboard.sent(turn, Some(number), Instant::now());
        }
        self.pass(number, if moves { turn } else { 0 }, command);
        true
    }

    // ----- the pointer -----

    /// Notes what the page is sent of the user.
    pub(in crate::page::remote) fn note(&mut self, number: u64, command: &Command) {
        let (point, kind) = match command {
            // It is no place, and the page in front holds the pointer.
            Command::Mouse { kind: MouseKind::Push, .. } => return,
            Command::Mouse { kind, point, mods } => {
                self.pointer = (*point, *mods);
                (*point, Some(*kind))
            }
            Command::Wheel { point, mods, .. } => {
                self.pointer = (*point, *mods);
                (*point, None)
            }
            Command::Scroll(x, y) => return self.scrolled((*x, *y)),
            _ => return,
        };
        let press = match kind {
            Some(MouseKind::Move | MouseKind::Leave | MouseKind::Push) => return,
            Some(MouseKind::Down(button)) => {
                self.downs.retain(|d| d.0 != button);
                self.downs.push((button, number));
                None
            }
            Some(MouseKind::Up(button)) => {
                let at = self.downs.iter().position(|d| d.0 == button);
                at.map(|at| self.downs.swap_remove(at).1)
            }
            None => None,
        };
        let point = (point.0 + self.scroll.0, point.1 + self.scroll.1);
        let is_there = |n: u32| self.whole(n).is_some_and(|w| w.place(point).1);
        let over: Vec<(u32, u32)> = self.frames.iter().filter(|(n, _)| is_there(**n)).map(|(n, f)| (*n, f.room)).collect();
        if matches!(kind, Some(MouseKind::Down(_))) {
            // Beside all frames it is for the page. But that can leave the keyboard where it
            // was: a button beside an editor does.
            if over.is_empty() && self.keyboard.focus().is_none() {
                match self.frames.is_empty() {
                    true => self.keyboard.alone(),
                    false => self.keyboard.beside(number, Instant::now()),
                }
            } else {
                self.keyboard.sent(number, None, Instant::now());
            }
        }
        keep(&mut self.recent, Given { number, when: Instant::now(), command: command.clone(), point, over, press });
    }

    /// What is around a frame says that the input of this number was for that. What it was
    /// is taken from what the browser has sent there.
    pub(super) fn input(&mut self, number: u32, turn: u64, act: Act) {
        let Some((parent, open)) = self.frames.get(&number).map(|f| (f.parent, f.open)) else { return };
        let pointer = (self.pointer.0.0 + self.scroll.0, self.pointer.0.1 + self.scroll.1);
        let wanted = hand::command(act);
        let kind = match wanted {
            Command::Mouse { kind, .. } => Some(kind),
            Command::Wheel { .. } => None,
            Command::Drag { drag, .. } => return self.drag_in(number, drag.step),
            // Keys do not go through the page. If it has this one, it takes the keyboard to
            // be in the frame.
            Command::Key { .. } | Command::Paste { .. } => {
                if self.keyboard.is_at(turn, parent) {
                    self.settle_keys(Some(number));
                }
                return;
            }
            _ => return,
        };
        let command = match kind {
            Some(MouseKind::Move) => {
                let Some(whole) = self.whole(number).filter(|_| open) else { return };
                let deeper = |n: u32| self.is_within(n, number) && self.whole(n).is_some_and(|w| w.place(pointer).1);
                if !self.hovered.is_some_and(deeper) {
                    self.hovered = Some(number);
                    let hover = self.frames.get(&number).and_then(|f| f.hover.clone());
                    self.out.extend(hover);
                }
                Command::Mouse { kind: MouseKind::Move, point: whole.place(pointer).0, mods: self.pointer.1 }
            }
            Some(MouseKind::Leave) => {
                if !open {
                    return;
                }
                if self.hovered.is_some_and(|h| self.is_within(h, number)) {
                    self.hovered = parent;
                    let hover = match parent.and_then(|p| self.frames.get(&p)) {
                        Some(frame) => frame.hover.clone(),
                        None => self.hover.clone(),
                    };
                    self.out.extend(hover);
                }
                Command::Mouse { kind: MouseKind::Leave, point: (-1.0, -1.0), mods: self.pointer.1 }
            }
            _ => return self.input_at(number, parent, turn, kind),
        };
        self.pass(number, 0, &command);
    }

    /// The same for what has a place: a button, or the wheel without a `kind`.
    fn input_at(&mut self, number: u32, parent: Option<u32>, turn: u64, kind: Option<MouseKind>) {
        let sent = match parent {
            None => &mut self.recent,
            Some(parent) => match self.frames.get_mut(&parent) {
                Some(frame) => &mut frame.recent,
                None => return,
            },
        };
        let same = |g: &Given| {
            g.number == turn
                && match &g.command {
                    Command::Mouse { kind: is, .. } => Some(*is) == kind,
                    _ => kind.is_none(),
                }
        };
        let Some(given) = sent.iter().position(same).and_then(|at| sent.remove(at)) else { return };
        let presses = matches!(kind, Some(MouseKind::Down(_)));
        // The keys after it wait.
        let decides = presses && self.keyboard.is_at(turn, parent);
        let fresh = given.when.elapsed() < PASSED_ON;
        let whole = self.whole(number);
        let Some(frame) = self.frames.get_mut(&number) else { return };
        let may = frame.open
            && match kind {
                Some(MouseKind::Up(_)) => {
                    let at = frame.downs.iter().position(|d| Some(*d) == given.press);
                    at.and_then(|at| frame.downs.remove(at)).is_some()
                }
                _ => (fresh || decides) && given.over.contains(&(number, frame.room)),
            };
        let Some(whole) = whole.filter(|_| may) else {
            if decides {
                // It was not there, or showed something else.
                self.miss(Some(number));
            }
            return;
        };
        let mut command = given.command.clone();
        match &mut command {
            Command::Wheel { delta, notched, mods, .. } => {
                let State { scroll, most, wheel, .. } = frame.state;
                let moves = |d: f32, at: f32, most: f32| d < 0.0 && at > 0.0 || d > 0.0 && at < most - 0.5;
                let able = moves(delta.0, scroll.0, most.0) || moves(delta.1, scroll.1, most.1);
                // One in it may want that.
                let deeper = given.over.iter().any(|(n, _)| self.frames.get(n).is_some_and(|f| f.parent == Some(number)));
                let Some(frame) = self.frames.get_mut(&number) else { return };
                // One movement stays with what it began to scroll.
                let going = frame.gesture.filter(|(at, _)| at.elapsed() < GESTURE).map(|g| g.1);
                // Two fingers that spread are for it if the page says so; they scroll nothing.
                let inside = mods.ctrl || going.unwrap_or(able || wheel || deeper);
                if !mods.ctrl {
                    frame.gesture = Some((Instant::now(), inside));
                }
                if !inside {
                    return self.say_up(number, Word::Wheel(turn, *delta, *notched));
                }
                note(&mut frame.wheels, (turn, *delta, *notched));
            }
            _ if presses => {
                (frame.pressed, frame.touched) = (Some(given.when), Some(given.when));
                frame.menu = (kind == Some(MouseKind::Down(2))).then_some(given.when);
                note(&mut frame.downs, turn);
            }
            _ => {}
        }
        if decides {
            // There may be a frame in it at that point. Or one in it has the keyboard, and
            // keeps it if the document wants that.
            let inner = |n: u32| n != number && self.is_within(n, number);
            if given.over.iter().any(|o| inner(o.0)) || self.keyboard.focus().is_some_and(inner) {
                self.keyboard.goes(Some(number));
            } else {
                self.settle_keys(Some(number));
            }
        }
        if let Command::Mouse { point, .. } | Command::Wheel { point, .. } = &mut command {
            *point = whole.place(given.point).0;
        }
        if let Some(frame) = self.frames.get_mut(&number) {
            keep(&mut frame.recent, given);
        }
        self.pass(number, turn, &command);
    }

    /// Sends input to a frame, which is at rest again when it says so.
    pub(super) fn pass(&mut self, number: u32, turn: u64, command: &Command) {
        let (Some(act), Some(frame)) = (hand::act(command), self.frames.get_mut(&number)) else { return };
        frame.state.busy = true;
        self.say_to(number, Word::Act(turn, act));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn given(number: u64, command: Command) -> Given {
        Given { number, when: Instant::now(), command, point: (0.0, 0.0), over: Vec::new(), press: None }
    }

    #[test]
    fn a_press_is_noted_longer_than_the_wheel() {
        let mut all = VecDeque::new();
        let wheel = || Command::Wheel { point: (0.0, 0.0), delta: (0.0, 1.0), mods: Mods::default(), notched: false };
        keep(&mut all, given(1, Command::Mouse { kind: MouseKind::Down(0), point: (0.0, 0.0), mods: Mods::default() }));
        (2..500).for_each(|n| keep(&mut all, given(n, wheel())));
        assert_eq!((all.len(), all[0].number, all[1].number), (RECENT, 1, 500 - RECENT as u64 + 1));
    }

    #[test]
    fn only_so_much_waits() {
        let key = |paste: usize| {
            let paste = Some("a".repeat(paste));
            (1, Request::Session(Command::Key { key: Key::Enter, mods: Mods::default(), down: true, paste }))
        };
        assert!(is_typed(Some(&key(0))) && !is_typed(Some(&(1, Request::Part))) && !is_typed(None));
        let few: VecDeque<_> = [key(MAX_PASTED), key(0)].into();
        let much: VecDeque<_> = [key(MAX_PASTED), key(1)].into();
        let many: VecDeque<_> = (0..=MAX_WAITING).map(|_| key(0)).collect();
        let rich = |html: usize| {
            let (text, html) = ("a".repeat(MAX_PASTED), "a".repeat(html));
            (1, Request::Session(Command::Paste { key: Key::Text("v".into()), mods: Mods::default(), text, html, files: Vec::new() }))
        };
        assert!(is_typed(Some(&rich(0))) && !is_too_much(&[rich(0)].into()) && is_too_much(&[rich(1)].into()));
        assert!(!is_too_much(&few) && is_too_much(&much) && is_too_much(&many));
    }

    #[test]
    fn what_is_no_input_does_not_wait_for_keys() {
        let key = || Request::Session(Command::Key { key: Key::Enter, mods: Mods::default(), down: true, paste: None });
        let mouse = |kind| Request::Session(Command::Mouse { kind, point: (0.0, 0.0), mods: Mods::default() });
        let size = || Request::Session(Command::Resize(Viewport::default()));
        let leave = || Request::Session(Command::Leave);
        let first = |all: Vec<Request>| overtakes(&(1..).zip(all).collect());
        assert_eq!(first(vec![key(), key()]), None);
        assert_eq!(first(vec![key(), Request::Session(Command::Eval("1".into())), leave(), size()]), Some(2));
        assert_eq!(first(vec![key(), mouse(MouseKind::Move), size()]), Some(2));
        // It would be a click on something else.
        assert_eq!(first(vec![key(), mouse(MouseKind::Up(0)), size()]), None);
        assert_eq!(first(vec![key(), mouse(MouseKind::Up(0)), size(), Request::Part]), Some(3));
    }
}
