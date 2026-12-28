//! In the process of a page: what stands for the document of a frame that another
//! process has, see `lean_ipc::far_frame`. The thread of the frame passes on to the
//! browser what the page tells it, and tells the page when that document has
//! loaded and what it writes. It shows a box in one colour.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

use lean_ipc::far_frame::{self as wire, Screen, Word, MAX_LETTER};
use lean_ipc::act::Act;
use lean_ipc::frame_want::UNKNOWN;
use lean_ipc::still::{Up, Window, MAX_DOCUMENT};
use lean_ipc::want::Got;
use lean_paint::DisplayList;

use super::*;
use crate::frames::{Letter, Spot};
use crate::script_host::Bell;
use crate::session::{supply, Far, FullscreenAsk, Supplied, Supply};

/// Words that wait for a frame. The browser sends one letter for each that was
/// written, so more than this is a frame that does not come to read.
const MAX_WORDS: usize = 4000;

/// What the browser has said about a frame, and whom to wake for it.
struct Inbox {
    words: VecDeque<Word>,
    /// A document that is for this process after all, and the end where its bytes are read.
    home: Option<(Got, Supplied, bool)>,
    mail: Arc<Mailbox>,
}

/// Those of this process, by number.
static ALL: Mutex<BTreeMap<u32, Inbox>> = Mutex::new(BTreeMap::new());

/// The other end of these, also when the stand-in has made room for the document. The
/// browser says of each when it is over.
static HOMES: Mutex<BTreeMap<u32, Supply>> = Mutex::new(BTreeMap::new());

/// How input is written, which only the window knows.
static ACTS: OnceLock<fn(&Command) -> Option<Act>> = OnceLock::new();

fn all() -> MutexGuard<'static, BTreeMap<u32, Inbox>> {
    ALL.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Sets how input is written.
pub(crate) fn write_acts(write: fn(&Command) -> Option<Act>) {
    let _ = ACTS.set(write);
}

/// The browser says something about a frame. Returns it if there is no stand-in
/// for that here.
pub(crate) fn hear(number: u32, word: Word) -> Option<Word> {
    let word = take_bytes(number, word)?;
    let mail = {
        let mut all = all();
        let Some(inbox) = all.get_mut(&number) else { return Some(word) };
        if let Word::Home(got, replace) = word {
            let (from, to) = supply(MAX_DOCUMENT);
            homes().insert(number, from);
            inbox.home = Some((*got, to, replace));
        } else if inbox.words.len() < MAX_WORDS || !matches!(word, Word::Letter(_)) {
            inbox.words.push_back(word);
        }
        inbox.mail.clone()
    };
    mail.poke();
    None
}

fn homes() -> MutexGuard<'static, BTreeMap<u32, Supply>> {
    HOMES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Hands on the bytes of a document that has come home. Any other word is returned.
fn take_bytes(number: u32, word: Word) -> Option<Word> {
    let mut homes = homes();
    match word {
        Word::Bytes(bytes) => match homes.get_mut(&number) {
            Some(home) => {
                if !home.push(bytes) {
                    close_later(number);
                }
            }
            None => return Some(Word::Bytes(bytes)),
        },
        Word::All(why) => match homes.remove(&number) {
            Some(mut home) => home.end(why.map_or(Ok(()), Err)),
            None => return Some(Word::All(why)),
        },
        other => return Some(other),
    }
    None
}

/// A frame whose document has come home is gone: the browser need not fetch the rest. The
/// thread that reads must not wait until there is room to say so.
fn close_later(number: u32) {
    let say = move || {
        let _ = crate::far::line().map(|line| line.send(u64::from(number), Up::Far(Word::Close)));
    };
    // Else it comes, and is dropped here.
    let _ = std::thread::Builder::new().name("frame closes".into()).stack_size(128 << 10).spawn(say);
}

/// The browser is gone, and with it what still comes.
pub(crate) fn drop_homes() {
    homes().clear();
}

/// The connection to the other process. When it is dropped, that need not go on.
struct Line {
    number: u32,
    /// The document has come here, and may still arrive.
    is_home: std::cell::Cell<bool>,
}

impl Line {
    fn begin(number: u32, mail: &Arc<Mailbox>) -> Line {
        all().insert(number, Inbox { words: VecDeque::new(), home: None, mail: mail.clone() });
        mail.set_far(Some(number));
        Line { number, is_home: Default::default() }
    }

    fn say(&self, word: Word) {
        // If the browser is gone, so is this process soon.
        let _ = crate::far::line().map(|line| line.send(u64::from(self.number), Up::Far(word)));
    }

    fn next(&self) -> Option<Word> {
        all().get_mut(&self.number)?.words.pop_front()
    }

    fn home(&self) -> Option<(Got, Supplied, bool)> {
        let home = all().get_mut(&self.number)?.home.take();
        self.is_home.set(self.is_home.get() || home.is_some());
        home
    }
}

impl Drop for Line {
    fn drop(&mut self) {
        let inbox = all().remove(&self.number);
        if let Some(inbox) = &inbox {
            inbox.mail.set_far(None);
        }
        // Else it is said if the frame goes before all of that is here.
        if !self.is_home.get() {
            self.say(Word::Close);
        }
    }
}

fn window(v: Viewport) -> Window {
    let side = |v: f32| v.clamp(1.0, 32_768.0);
    Window { width: side(v.width), height: side(v.height), scale: v.device_pixel_ratio.clamp(0.25, 10.0) }
}

fn boxes(size: Viewport) -> Picture {
    let filled = |color| {
        let mut list = DisplayList::new();
        list.fill_rect(Rect::new(0.0, 0.0, size.width, size.height), color);
        Arc::new(list)
    };
    let (list, white) = (filled(Color::rgb(0, 0, 0)), filled(Color::rgb(255, 255, 255)));
    Picture { list, assets: RasterAssets::default(), at: Point::new(0.0, 0.0), white: Some(white), placeholder: true }
}

/// Documents as the browser is told of them.
pub(crate) fn near(spots: Vec<Spot>) -> Vec<wire::Near> {
    spots.into_iter().map(|s| wire::Near { id: s.id, around: s.around, name: s.name, origin: s.origin }).collect()
}

/// The same back.
pub(crate) fn spots(all: Vec<wire::Near>) -> Vec<Spot> {
    all.into_iter().map(|n| Spot { id: n.id, around: n.around, name: n.name, origin: n.origin }).collect()
}

impl Birth {
    /// Stands for a document in another process until something else is to be
    /// shown. Returns that, or `None` if the frame ends.
    pub(super) fn stand_in(&self, state: &mut State, target: Target, far: Far) -> Option<Next> {
        let (mail, group, me) = (&self.mail, &self.seat.group, self.seat.me);
        let line = Line::begin(far.frame, mail);
        if crate::far::line().is_none() {
            // Nobody could show it.
            drop(line);
            mail.news(News::Console("Warn: a frame stays empty: one of another site needs a process of its own".into()));
            state.loads += 1;
            state.settled = true;
            self.fail();
            return Some(Next::Rest);
        }
        let document = DOCUMENTS.fetch_add(1, Ordering::Relaxed);
        mail.set_document(document);
        let bell = Bell::default();
        let poke = mail.clone();
        bell.set_outer(Arc::new(move || poke.poke()));
        group.enter(me, document, far.origin, bell.clone());
        group.number(me, None);
        group.set_bytes(me, 0);
        line.say(Word::Claim(me));
        line.say(Word::EmbedderDark(state.embedder_dark));
        if let Some(size) = state.size {
            line.say(Word::Size(window(size)));
            mail.show(boxes(size));
        }
        line.say(Word::Shown(state.shown));
        line.say(Word::Visible(state.visible));

        let (before, mut told) = (state.loads, wire::State { busy: true, ..wire::State::default() });
        let mut around = None;
        // The number of the input that comes next.
        let mut turn = 0;
        let next = loop {
            if mail.is_ended() {
                break None;
            }
            while let Some(order) = mail.next() {
                match order {
                    Order::Login(..) => {}
                    Order::Go(target) => state.lead(*target),
                    Order::Size(size) => {
                        state.size = Some(size);
                        line.say(Word::Size(window(size)));
                        mail.show(boxes(size));
                    }
                    Order::EmbedderDark(on) => {
                        state.embedder_dark = on;
                        line.say(Word::EmbedderDark(on));
                    }
                    Order::Shown(on) => {
                        state.shown = on;
                        line.say(Word::Shown(on));
                    }
                    Order::Visible(on) => {
                        state.visible = on;
                        line.say(Word::Visible(on));
                        // A page that has stopped has given up what its frames look like.
                        if let Some(size) = state.size.filter(|_| on) {
                            mail.show(boxes(size));
                        }
                    }
                    Order::Covered(on) => line.say(Word::Covered(on)),
                    Order::DarkMode(on) => line.say(Word::Dark(on)),
                    Order::ReduceMotion(on) => line.say(Word::Motion(on)),
                    Order::Freeze => line.say(Word::Freeze),
                    // The browser says it to that process itself.
                    Order::Relieve(_) | Order::ForPrint(_) => {}
                    Order::Turn(number) => turn = number,
                    Order::Focus(back) => line.say(Word::Focus(std::mem::take(&mut turn), back)),
                    Order::Blur => line.say(Word::Blur),
                    Order::Take => line.say(Word::Take(std::mem::take(&mut turn))),
                    Order::Command(Command::Fullscreen(answer)) => line.say(Word::Screen(answer.into())),
                    Order::Permission(..) => {} // Resolved by Mailbox::next.
                    Order::Command(command) => {
                        let turn = std::mem::take(&mut turn);
                        if let Some(act) = ACTS.get().and_then(|write| write(&command)) {
                            line.say(Word::Act(turn, act));
                        }
                    }
                }
            }
            // Where the page leads it, as for any other frame.
            match self.pursue(state) {
                None => {}
                Some((target, Ok(Reply::Page(arrived)))) => {
                    state.begin(&target);
                    self.keep(state);
                    break Some(Next::Page(target, arrived));
                }
                Some((target, other)) => {
                    if self.note(other) {
                        state.begin(&target);
                        state.loads += 1;
                        self.fail();
                        self.keep(state);
                        break Some(Next::Rest);
                    }
                }
            }
            while let Some(word) = line.next() {
                match word {
                    Word::State(state) => told = state,
                    Word::Origin(origin) => {
                        // Script of the page hears of nothing but the origin.
                        group.enter(me, document, origin, bell.clone());
                    }
                    // In the process of a far frame, that one is told of all.
                    Word::Around(all) if !group.is_far() => group.put_into(me, document, spots(all)),
                    Word::Out(turn, back) => mail.news(News::Out(turn, back)),
                    Word::Wheel(turn, delta, notched) => mail.news(News::Wheel(turn, delta, notched)),
                    // As from a document that is here: the page checks that it may, and has
                    // the frame fill its own part.
                    Word::Screen(Screen::Ask(number, _)) => mail.news(News::Fullscreen(document, Some(FullscreenAsk::far(number)))),
                    Word::Screen(Screen::Left) => mail.news(News::Fullscreen(document, None)),
                    // Back to what was here before the frame went away.
                    Word::Travel(by) => {
                        if let Some(target) = state.back(by, &target.embedding) {
                            state.lead(target);
                            mail.poke();
                        }
                    }
                    Word::Letter(letter) => {
                        let wire::Letter { from, to, origin, target, port, text, .. } = *letter;
                        group.post(to, Letter { from, origin, target, port, text });
                    }
                    // Nobody says these here.
                    _ => {}
                }
            }
            if let Some((got, body, replace)) = line.home() {
                let to = Navigation::to(got.final_url.clone());
                match Arrived::of_frame_supply(&self.client, got, body, self.options.clone(), &target.embedding) {
                    Ok(arrived) => {
                        let step = if replace { Step::Same } else { Step::New };
                        let target = Target { to, inline: None, maker: None, step, embedding: target.embedding.clone() };
                        state.begin(&target);
                        self.keep(state);
                        break Some(Next::Page(target, Box::new(arrived)));
                    }
                    Err(why) => mail.news(News::Console(format!("Warn: a frame stays as it is: {why}"))),
                }
            }
            let own = group.letters(me, document).into_iter().map(|letter| (me, letter));
            for (to, letter) in own.chain(group.take_passing(me)) {
                let by = group.number_of(letter.from).unwrap_or(UNKNOWN);
                let Letter { from, target, port, text, .. } = letter;
                let letter = wire::Letter { from, to, by, origin: String::new(), target, port, text };
                if letter.fits() {
                    line.say(Word::Letter(Box::new(letter)));
                } else {
                    mail.news(News::Console(format!("Warn: a message to a frame was lost: it is longer than {MAX_LETTER} bytes")));
                }
            }
            if !group.is_far() {
                let spots = near(group.own());
                if around.as_ref() != Some(&spots) {
                    line.say(Word::Around(spots.clone()));
                    around = Some(spots);
                }
            }
            state.loads = before.saturating_add(told.loads);
            state.settled = told.settled;
            mail.set_status(Status {
                loads: state.loads,
                settled: state.settled,
                busy: told.busy || state.going.is_some(),
                editing: told.editing,
                // Whether the wheel moves it is seen where that is known.
                laid: false,
                ..Status::default()
            });
            mail.sleep(None);
            mail.wake_up();
        };
        // The next document has other frames.
        if !group.is_far() {
            group.put_into(me, document, Vec::new());
        }
        mail.set_document(0);
        next
    }
}
