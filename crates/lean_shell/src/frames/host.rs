//! In the process of a far frame: the frame, without the page around it. That is in
//! another process, see `lean_ipc::far_frame`. The document has the thread of an
//! ordinary frame ([`super::child`]); what the document around it would do is
//! done here, with what the browser says of that.
//!
//! What a far frame cannot do yet: lead other frames than its own elsewhere.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, Weak};

use lean_ipc::far_frame::{self as wire, Opened, Word};
use lean_ipc::frame_want::{Shown, UNKNOWN};
use lean_ipc::want::Got;
use lean_mem::MemoryPressure;
use lean_net::Client;
use lean_paint::{DisplayList, Point, RasterAssets, Rect};

use super::child::{self, Around, Birth};
use super::{Embedding, Group, Inline, Letter, Mailbox, News, Order, Seat, Step, Target, MAX_HEAP, MAX_IMAGES, TOP};
use crate::bars::Bar;
use crate::controls::PlayerControls;
use crate::options::Viewport;
use crate::script_host::Bell;
use crate::security::{Origin, PermissionAsk, WantsPermission};
use crate::session::{screen_told, Arrived, Command, FrameSaid, FullscreenAnswer, Navigation, SessionOptions, Supplied, Update};

/// What a far frame has to say.
#[derive(Debug)]
pub enum FarNews {
    /// To be passed on as it is.
    Word(Word),
    /// What a page would tell its browser. A [`Update::Navigate`] that is not for a
    /// new tab leads the page around it elsewhere.
    Update(Update),
    /// The last input was of no use to it.
    Unused(Command),
}

/// What a far frame looks like.
pub struct FarPicture {
    /// The commands. Far frames in it are black boxes.
    pub list: Arc<DisplayList>,
    /// The same with white boxes, if there are any.
    pub white: Option<Arc<DisplayList>>,
    /// What both need.
    pub assets: RasterAssets,
    /// The point of them that is at the top left corner.
    pub at: Point,
}

/// A frame of a page in another process.
pub struct FarPage {
    group: Arc<Group>,
    me: u32,
    mail: Arc<Mailbox>,
    bell: Bell,
    embedding: Embedding,
    /// What was said last.
    state: Option<wire::State>,
    inner: Vec<wire::Near>,
    places: Vec<wire::Place>,
    permissions: Permissions,
}

/// The browser echoes a request number. Keep it unique across documents in
/// this frame, including while a reply is in flight through the process pipe.
#[derive(Default)]
struct Permissions {
    last: u32,
    pending: Vec<(u32, u64, u32)>,
}

impl Permissions {
    fn ask(&mut self, document: u64, wish: &mut WantsPermission) -> bool {
        self.pending.retain(|p| p.1 == document);
        if wish.ask == PermissionAsk::StayAwake(false) {
            let Some(i) = self.pending.iter().position(|p| p.2 == wish.number) else { return false };
            wish.number = self.pending.swap_remove(i).0;
            return true;
        }
        let Some(next) = self.last.checked_add(1).filter(|_| self.pending.len() < 64) else { return false };
        self.last = next;
        self.pending.push((next, document, wish.number));
        wish.number = next;
        true
    }

    fn answer(&mut self, number: u32, answer: Option<String>) -> Option<Order> {
        let i = self.pending.iter().position(|p| p.0 == number)?;
        let (_, document, original) = self.pending.swap_remove(i);
        Some(Order::Permission(document, original, answer))
    }
}

/// The threads of such pages.
static ALIVE: AtomicUsize = AtomicUsize::new(0);

/// How many of them have not ended yet. After a page is dropped its scripts hear of that,
/// and may still say something.
pub fn far_pages() -> usize {
    ALIVE.load(Ordering::Acquire)
}

struct Alive;

impl Alive {
    fn new() -> Alive {
        ALIVE.fetch_add(1, Ordering::AcqRel);
        Alive
    }
}

impl Drop for Alive {
    fn drop(&mut self) {
        ALIVE.fetch_sub(1, Ordering::AcqRel);
    }
}

fn viewport(w: lean_ipc::still::Window) -> Viewport {
    Viewport { width: w.width, height: w.height, device_pixel_ratio: w.scale }
}

/// A letter from the browser. That has compared the origin that it is for with the
/// one that it knows of the frame. By now there may be another document of the same
/// site, so the group compares it once more with that.
fn received(letter: wire::Letter) -> Letter {
    let wire::Letter { from, origin, target, port, text, .. } = letter;
    Letter { from, origin, target, port, text }
}

impl FarPage {
    /// Shows a document whose bytes come with `body`. `room` is the number of the frame in
    /// this process. `ring` is called on any thread when there is something to
    /// [`look`](Self::look) at; `write` takes the letters of its scripts.
    pub fn open(
        client: &Arc<Client>,
        mut options: SessionOptions,
        room: u32,
        opened: Opened,
        body: Supplied,
        ring: Arc<dyn Fn() + Send + Sync>,
        write: impl Fn(wire::Letter) -> bool + Send + Sync + 'static,
    ) -> Result<FarPage, String> {
        let me = opened.me;
        if me == TOP {
            return Err("a frame that is the page".into());
        }
        let own = wire::block(room).ok_or("too many frames so far")?;
        let find = |id: u32| opened.around.iter().find(|n| n.id == id);
        let around = find(me).and_then(|n| n.around).and_then(find).or_else(|| find(TOP));
        let origin = around.and_then(|n| n.origin.clone().flatten());
        let embedding = Embedding::far(origin.as_deref(), room, &opened.sandbox, &opened.lent).in_safe_page(opened.safe);
        let size = viewport(opened.window);
        options.load.viewport = size;
        options.load.load_images = opened.images;
        options.dark = opened.dark;
        options.reduced_motion = opened.less_motion;
        options.painted_is_told = false;
        let load = &mut options.load;
        load.scripts.max_heap = load.scripts.max_heap.min(MAX_HEAP);
        load.image_decoded_budget = load.image_decoded_budget.min(MAX_IMAGES);

        let bell = Bell::default();
        bell.set_outer(ring);
        // It knows who has written, by the numbers of the browser.
        let numbers: Arc<OnceLock<Weak<Group>>> = Arc::default();
        let known = numbers.clone();
        let post = move |to: u32, letter: Letter| {
            let by = known.get().and_then(Weak::upgrade).and_then(|g| g.number_of(letter.from)).unwrap_or(UNKNOWN);
            let Letter { target, port, text, .. } = letter;
            let letter = wire::Letter { from: letter.from, to, by, origin: String::new(), target, port, text };
            letter.fits() && write(letter)
        };
        let group = Arc::new(Group::of_far(me, own, bell.clone(), post));
        let _ = numbers.set(Arc::downgrade(&group));
        group.reflect(child::spots(opened.around));
        let mail = Arc::new(Mailbox::new(group.clone(), TOP));
        group.set_mail(me, mail.clone());
        group.keep(me, &mail, 0, Vec::new());
        group.number(me, Some(opened.document));

        let got = Got {
            status: 200,
            headers: opened.headers,
            final_url: opened.url.clone(),
            charset: opened.charset,
            shown: Some(Shown { document: opened.document, kind: opened.kind, referrer: opened.referrer, hides: opened.hides }),
            ..Got::default()
        };
        let arrived = Arrived::of_frame_supply(client, got, body, options.clone(), &embedding)?;
        let target = Target { to: Navigation::to(opened.url), inline: None, maker: None, step: Step::New, embedding: embedding.clone() };
        let seat = Seat { group: group.clone(), me, document: 0, depth: usize::from(opened.depth.max(1)), name: group.name(me) };
        // The page is not here, so nobody is its guest.
        let around = Around { origin: Origin::opaque(), hosts: Arc::new(AtomicBool::new(false)) };
        let birth = Birth { client: client.clone(), options, seat, mail: mail.clone(), around };
        mail.order(Order::Size(size));
        let thread = std::thread::Builder::new().name("frame".into()).stack_size(8 << 20);
        let alive = Alive::new();
        let live = move || {
            let _alive = alive;
            child::live_from(birth, size, target, arrived);
        };
        thread.spawn(lean_sys::same_job(live)).map_err(|e| e.to_string())?;
        Ok(FarPage { group, me, mail, bell, embedding, state: None, inner: Vec::new(), places: Vec::new(), permissions: Permissions::default() })
    }

    /// Input of the user, and its number, see [`PageSession::set_turn`](crate::session::PageSession::set_turn).
    pub fn command(&mut self, turn: u64, command: Command) {
        // The browser waits to hear that it is at rest again.
        self.state = None;
        if let Command::ExtensionIn { frame, text } = command {
            if !self.group.tell_world(frame, text) {
                self.mail.news(News::Extension(Box::new(FrameSaid::gone(frame))));
            }
            return;
        }
        if turn != 0 {
            self.mail.order(Order::Turn(turn));
        }
        if let Command::Permission { number, answer } = command {
            if let Some(order) = self.permissions.answer(number, answer) {
                self.mail.order(order);
            }
            return;
        }
        self.mail.order(Order::Command(command));
    }

    /// What the browser says of the frame.
    pub fn hear(&mut self, word: Word) {
        self.state = None;
        if let Word::Focus(turn, _) | Word::Take(turn) = word {
            self.mail.order(Order::Turn(turn));
        }
        self.mail.order(match word {
            Word::Size(window) => Order::Size(viewport(window)),
            Word::EmbedderDark(on) => Order::EmbedderDark(on),
            Word::Shown(on) => Order::Shown(on),
            Word::Visible(on) => Order::Visible(on),
            Word::Covered(on) => Order::Covered(on),
            Word::Dark(on) => Order::DarkMode(on),
            Word::Motion(on) => Order::ReduceMotion(on),
            Word::Freeze => Order::Freeze,
            Word::Relieve(true) => Order::Relieve(MemoryPressure::Critical),
            Word::Relieve(false) => Order::Relieve(MemoryPressure::Moderate),
            Word::Focus(_, back) => Order::Focus(back),
            Word::Blur => Order::Blur,
            Word::Take(_) => Order::Take,
            Word::Choose(entry) => Order::Command(Command::Choose(entry.map(|e| e as usize))),
            // What becomes of its question, or that nothing fills the screen any more.
            Word::Screen(said) => match FullscreenAnswer::of(said) {
                Some(answer) => Order::Command(Command::Fullscreen(answer)),
                None => return,
            },
            Word::Around(all) => return self.group.reflect(child::spots(all)),
            Word::Letter(letter) => {
                let to = letter.to;
                self.group.post(to, received(*letter));
                return;
            }
            // Nobody says these here.
            _ => return,
        });
    }

    /// Takes what has come of it. Its picture stays until it is
    /// [taken](Self::picture).
    pub fn look(&mut self) -> Vec<FarNews> {
        self.bell.hush();
        let mut out = Vec::new();
        let around = self.group.around(self.me).unwrap_or(TOP);
        for (_, wish) in self.group.wishes(around).into_iter().filter(|(id, _)| *id == self.me) {
            let embedding = match &wish.maker {
                Some(maker) if wish.inline.is_some() => self.embedding.clone().made_by(maker, None),
                _ => self.embedding.clone(),
            };
            // What the document around it says to that is known to the browser, for
            // all but what is in the page itself.
            let inline = wish.inline.filter(|i| matches!(&**i, Inline::Blob(..)));
            let maker = wish.maker.filter(|_| inline.is_some());
            self.mail.order(Order::Go(Box::new(Target { to: wish.to, inline, maker, step: wish.step, embedding })));
        }
        if let Some(to) = self.group.take_away() {
            out.push(FarNews::Update(Update::Navigate { to, new_tab: false, replace: false }));
        }
        for news in self.mail.take_news() {
            out.push(match news {
                News::Hover(cursor, link) => FarNews::Update(Update::Hover { cursor, link }),
                News::Login(..) => continue,
                News::Popup(popup) => FarNews::Update(Update::Popup(popup)),
                News::Menu(menu) => FarNews::Update(Update::Menu(menu)),
                News::Clipboard(text) => FarNews::Update(Update::Clipboard(text)),
                News::Copied(both) => FarNews::Update(Update::Copied(both)),
                News::Key(key, mods) => FarNews::Unused(Command::Key { key, mods, down: true, paste: None }),
                News::Travel(by) => FarNews::Word(Word::Travel(by)),
                News::Out(turn, back) => FarNews::Word(Word::Out(turn, back)),
                News::Kept(turn, stays) => FarNews::Word(Word::Kept(turn, stays)),
                // The browser has not asked about this one.
                News::Wheel(0, ..) => continue,
                News::Wheel(turn, ..) => FarNews::Word(Word::Unused(turn)),
                News::Open(to) => FarNews::Update(Update::Navigate { to, new_tab: true, replace: false }),
                News::Files(ask, multiple, folder) => FarNews::Update(Update::Files { ask, multiple, folder }),
                News::Permission(document, mut wish) => {
                    if document != self.mail.document() {
                        continue;
                    }
                    if !self.permissions.ask(document, &mut wish) {
                        if wish.ask != PermissionAsk::StayAwake(false) {
                            self.mail.order(Order::Permission(document, wish.number, None));
                        }
                        continue;
                    }
                    FarNews::Update(Update::Permission(wish))
                }
                News::Save(what) => FarNews::Update(Update::Save(what)),
                News::Found(found) => FarNews::Update(Update::Found(found)),
                News::Extension(said) => FarNews::Update(Update::ExtensionIn(said)),
                News::Outside(to, origin) => FarNews::Update(Update::Outside { to, origin }),
                News::Drag(start) => FarNews::Update(Update::Drag(start)),
                News::DragTold(effect, dropped) => FarNews::Update(Update::DragTold { effect, dropped }),
                News::Fullscreen(_, ask) => FarNews::Word(Word::Screen(screen_told(ask.as_ref()))),
                // The browser knows the names.
                News::FullscreenName(_) | News::Console(_) => continue,
            });
        }
        let inner = child::near(self.group.own());
        if inner != self.inner {
            out.push(FarNews::Word(Word::Around(inner.clone())));
            self.inner = inner;
        }
        let places = self.mail.places();
        if places != self.places {
            out.push(FarNews::Word(Word::Places(places.clone())));
            self.places = places;
        }
        let s = self.mail.status();
        let state = wire::State {
            // Of a page that has not begun yet, or has ended, nobody hears.
            document: self.group.number_of(self.me).unwrap_or(UNKNOWN),
            loads: s.loads,
            settled: s.settled,
            busy: s.busy,
            frozen: s.frozen && self.group.may_discard(),
            editing: s.editing,
            wheel: s.wheel || !s.laid,
            scroll: s.scroll,
            most: s.most,
        };
        // After what else there is: when it is at rest, that has been said.
        if self.state != Some(state) {
            self.state = Some(state);
            out.push(FarNews::Word(Word::State(state)));
        }
        out
    }

    /// The scrollbars that are drawn over it, relative to it.
    pub fn bars(&self) -> Vec<Bar> {
        self.mail.bars()
    }

    /// The same for the controls of players.
    pub fn players(&self) -> Vec<PlayerControls> {
        self.mail.players()
    }

    /// Where matches of what the user looks for are, relative to it, and the one that he has
    /// gone to.
    pub fn found(&self) -> [Vec<Rect>; 2] {
        self.mail.found()
    }

    /// Takes the picture that waits: the commands, and the point of them that is at
    /// the top left corner. `None` for the commands if the frame is empty now.
    pub fn picture(&self) -> Option<Option<FarPicture>> {
        let (picture, blank) = self.mail.take_picture();
        match picture {
            Some(p) => Some(Some(FarPicture { list: p.list, white: p.white, assets: p.assets, at: p.at })),
            None => blank.then_some(None),
        }
    }
}

impl Drop for FarPage {
    fn drop(&mut self) {
        // Its thread ends by itself, also out of a script.
        self.mail.end();
        // Group and mailbox hold each other.
        self.group.remove(self.me);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_numbers_in_flight_do_not_repeat_on_navigation() {
        let mut permissions = Permissions::default();
        let ask = || WantsPermission { number: 1, origin: String::new(), ask: PermissionAsk::Place };
        let (mut old, mut new) = (ask(), ask());
        assert!(permissions.ask(5, &mut old));
        assert!(permissions.ask(6, &mut new));
        assert!(permissions.answer(old.number, Some("old".into())).is_none());
        assert!(matches!(permissions.answer(new.number, None), Some(Order::Permission(6, 1, None))));
    }

    #[test]
    fn a_letter_is_not_for_the_document_that_came_meanwhile() {
        let group = Group::default();
        group.enter(TOP, 0, Some("https://two.shared.test".into()), Bell::default());
        for target in ["https://one.shared.test", "https://two.shared.test", "*"] {
            let letter = wire::Letter { target: target.into(), text: target.into(), ..wire::Letter::default() };
            assert!(group.post(TOP, received(letter)));
        }
        let read: Vec<String> = group.letters(TOP, 0).into_iter().map(|l| l.text).collect();
        assert_eq!(read, ["https://two.shared.test", "*"]);
    }
}
