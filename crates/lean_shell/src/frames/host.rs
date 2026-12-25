//! In the process of a far frame: the frame, without the page around it. That is in
//! another process, see `lean_ipc::far_frame`. The document has the thread of an
//! ordinary frame ([`super::child`]); what the document around it would do is
//! done here, with what the browser says of that.
//!
//! What a far frame cannot do yet: fill the screen, have files chosen or saved, and
//! lead other frames than its own elsewhere.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, OnceLock, Weak};

use lean_ipc::far_frame::{self as wire, Opened, Word};
use lean_ipc::frame_want::{Shown, UNKNOWN};
use lean_ipc::want::Got;
use lean_net::Client;
use lean_paint::{DisplayList, Point, RasterAssets};

use super::child::{self, Around, Birth};
use super::{Embedding, Group, Inline, Letter, Mailbox, News, Order, Seat, Spot, Step, Target, MAX_HEAP, MAX_IMAGES, TOP};
use crate::options::Viewport;
use crate::script_host::Bell;
use crate::security::Origin;
use crate::session::{Arrived, Command, FullscreenAnswer, Navigation, SessionOptions, Update};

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

/// A frame of a page in another process.
pub struct FarPage {
    group: Arc<Group>,
    me: u32,
    mail: Arc<Mailbox>,
    bell: Bell,
    embedding: Embedding,
    /// What was said last.
    state: Option<wire::State>,
    inner: usize,
}

fn spots(all: Vec<wire::Near>) -> Vec<Spot> {
    all.into_iter().map(|n| Spot { id: n.id, around: (n.id != TOP).then_some(TOP), name: n.name, origin: n.origin }).collect()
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
    /// Shows a document whose bytes are here. `room` is the number of the frame in
    /// this process. `ring` is called on any thread when there is something to
    /// [`look`](Self::look) at; `write` takes the letters of its scripts.
    pub fn open(
        client: &Arc<Client>,
        mut options: SessionOptions,
        room: u32,
        opened: Opened,
        bytes: Vec<u8>,
        ring: Arc<dyn Fn() + Send + Sync>,
        write: impl Fn(wire::Letter) -> bool + Send + Sync + 'static,
    ) -> Result<FarPage, String> {
        let me = opened.me;
        if me == TOP {
            return Err("a frame that is the page".into());
        }
        let origin = opened.around.iter().find(|n| n.id == TOP).and_then(|n| n.origin.clone().flatten());
        let embedding = Embedding::far(origin.as_deref(), room, &opened.sandbox);
        let size = viewport(opened.window);
        options.load.viewport = size;
        options.load.load_images = opened.images;
        options.dark = opened.dark;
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
            // A frame in this one is not known elsewhere.
            let letter = wire::Letter { from: me, to, by, origin: String::new(), target, port, text };
            letter.fits() && write(letter)
        };
        let group = Arc::new(Group::of_far(me, bell.clone(), post));
        let _ = numbers.set(Arc::downgrade(&group));
        group.reflect(spots(opened.around));
        let mail = Arc::new(Mailbox::new(group.clone(), TOP));
        group.set_mail(me, mail.clone());
        group.keep(me, &mail, 0, Vec::new());
        group.number(me, Some(opened.document));

        let got = Got {
            status: 200,
            headers: opened.headers,
            final_url: opened.url.clone(),
            charset: opened.charset,
            shown: Some(Shown { document: opened.document, kind: opened.kind, referrer: opened.referrer }),
            ..Got::default()
        };
        let arrived = Arrived::of_frame(client, got, bytes, options.clone(), &embedding)?;
        let target = Target { to: Navigation::to(opened.url), inline: None, maker: None, step: Step::New, embedding: embedding.clone() };
        let seat = Seat { group: group.clone(), me, document: 0, depth: 1, name: group.name(me) };
        // The page is not here, so nobody is its guest.
        let around = Around { origin: Origin::opaque(), hosts: Arc::new(AtomicBool::new(false)) };
        let birth = Birth { client: client.clone(), options, seat, mail: mail.clone(), around };
        mail.order(Order::Size(size));
        let thread = std::thread::Builder::new().name("frame".into()).stack_size(8 << 20);
        thread.spawn(lean_sys::same_job(move || child::live_from(birth, size, target, arrived))).map_err(|e| e.to_string())?;
        Ok(FarPage { group, me, mail, bell, embedding, state: None, inner: 0 })
    }

    /// Input of the user.
    pub fn command(&mut self, command: Command) {
        // The browser waits to hear that it is at rest again.
        self.state = None;
        self.mail.order(Order::Command(command));
    }

    /// What the browser says of the frame.
    pub fn hear(&mut self, word: Word) {
        self.state = None;
        self.mail.order(match word {
            Word::Size(window) => Order::Size(viewport(window)),
            Word::Shown(on) => Order::Shown(on),
            Word::Visible(on) => Order::Visible(on),
            Word::Covered(on) => Order::Covered(on),
            Word::Dark(on) => Order::DarkMode(on),
            Word::Motion(on) => Order::ReduceMotion(on),
            Word::Freeze => Order::Freeze,
            Word::Focus(back) => Order::Focus(back),
            Word::Blur => Order::Blur,
            Word::Choose(entry) => Order::Command(Command::Choose(entry.map(|e| e as usize))),
            Word::Around(all) => return self.group.reflect(spots(all)),
            Word::Letter(letter) => {
                self.group.post(self.me, received(*letter));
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
        for (_, wish) in self.group.wishes(TOP).into_iter().filter(|(id, _)| *id == self.me) {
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
                News::Popup(popup) => FarNews::Update(Update::Popup(popup)),
                News::Clipboard(text) => FarNews::Update(Update::Clipboard(text)),
                News::Key(key, mods) => FarNews::Unused(Command::Key { key, mods, down: true, paste: None }),
                News::Out(back) => FarNews::Word(Word::Out(back)),
                News::Open(to) => FarNews::Update(Update::Navigate { to, new_tab: true, replace: false }),
                News::Files(ask, _) => {
                    self.mail.order(Order::Command(Command::Files { ask, paths: Vec::new() }));
                    continue;
                }
                News::Fullscreen(_, Some(ask)) => {
                    self.mail.order(Order::Command(Command::Fullscreen(FullscreenAnswer::Refused(ask.number))));
                    continue;
                }
                News::Fullscreen(_, None) | News::FullscreenName(_) | News::Save(_) | News::Console(_) => continue,
            });
        }
        let inner = self.group.count(self.me);
        if inner != self.inner {
            self.inner = inner;
            out.push(FarNews::Word(Word::Inner(u32::try_from(inner).unwrap_or(u32::MAX))));
        }
        let s = self.mail.status();
        let state = wire::State {
            // Of a page that has not begun yet, or has ended, nobody hears.
            document: self.group.number_of(self.me).unwrap_or(UNKNOWN),
            loads: s.loads,
            settled: s.settled,
            busy: s.busy,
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

    /// Takes the picture that waits: the commands, and the point of them that is at
    /// the top left corner. `None` for the commands if the frame is empty now.
    pub fn picture(&self) -> Option<Option<(Arc<DisplayList>, RasterAssets, Point)>> {
        let (picture, blank) = self.mail.take_picture();
        match picture {
            Some(p) => Some(Some((p.list, p.assets, p.at))),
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
