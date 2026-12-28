//! All documents of a page: who is in whom, and what they send each other.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use lean_js::BroadcastGroup;

use super::mail::{Inline, Mailbox, Wish};
use crate::script_host::Bell;
use crate::session::Navigation;

mod mirror;

/// Letters that a document has not read yet, and their bytes.
const MAX_LETTERS: usize = 2000;
const MAX_LETTER_BYTES: usize = 32 << 20;
/// What a frame counts for before it has told what it takes.
const GUESS: usize = 2 << 20;

/// What all frames of a page may keep to go back to: `srcdoc` texts and blobs,
/// which nobody can send for again. It counts for no heap of a script. Who keeps
/// most makes room first, so each of n frames is sure of the nth part.
const MAX_KEPT: usize = 32 << 20;

/// The document of the page itself.
pub(crate) const TOP: u32 = 0;

/// A message from the script of one document to that of another.
pub(crate) struct Letter {
    pub from: u32,
    /// The origin of the sender.
    pub origin: String,
    /// The origin that it is for, or `*`.
    pub target: String,
    /// The port that it goes to instead of the window.
    pub port: Option<String>,
    pub text: String,
}

#[derive(Default)]
struct Member {
    around: Option<u32>,
    /// The document that it is in, see [`Mailbox::document`].
    within: u64,
    /// In the order of the elements.
    children: Vec<u32>,
    name: String,
    /// `None` if it is like no other.
    origin: Option<String>,
    /// It has a document, not only an empty one.
    entered: bool,
    /// That document reads its letters.
    reads: bool,
    bell: Bell,
    inbox: VecDeque<Letter>,
    inbox_bytes: usize,
    mail: Option<Arc<Mailbox>>,
    bytes: usize,
    /// The bytes of the document that is shown, if it is an [`Inline`] one.
    shown: usize,
    /// What its history can go back or on to, the closest first. The frame
    /// itself only knows of them, so that they can be let go of from here.
    kept: Vec<Arc<Inline>>,
    /// Where it was led last, until the document around it has seen to that. One
    /// by its own document and one by others: which of them counts depends on
    /// whether that document is still there then.
    wishes: Vec<Wish>,
    /// See [`Group::number`].
    number: Option<u32>,
    /// Another process has its document, and it is known only by what is said of it.
    /// The stand-in for a far frame is not one of these.
    foreign: bool,
    /// The browser knows of a document in it that extensions are in.
    world: bool,
    /// Letters to those of them that are in this one.
    passing: Vec<(u32, Letter)>,
}

impl Member {
    /// See [`Mailbox::document`].
    fn document(&self) -> u64 {
        self.mail.as_ref().map_or(0, |m| m.document())
    }

    fn kept_bytes(&self) -> usize {
        self.kept.iter().map(|i| i.bytes()).sum()
    }

    /// Nobody reads letters here any more. Those that are here are lost.
    fn close_box(&mut self) {
        self.reads = false;
        self.inbox.clear();
        self.inbox_bytes = 0;
    }
}

#[derive(Default)]
struct Tree {
    last: u32,
    /// Grows whenever an engine may have to know something else.
    version: u64,
    members: BTreeMap<u32, Member>,
    /// Where a frame leads the page.
    away: Option<Navigation>,
}

impl Tree {
    /// Lets go of old documents until all fit. Who holds most gives first, but
    /// is left what everybody can have: so there is always somebody to give.
    /// Returns what is to be dropped.
    fn make_room(&mut self) -> Vec<Arc<Inline>> {
        let mut gone = Vec::new();
        loop {
            let holders = self.members.values().filter(|m| m.kept_bytes() > 0).count();
            let all: usize = self.members.values().map(Member::kept_bytes).sum();
            if all <= MAX_KEPT {
                return gone;
            }
            let Some(m) = self.members.values_mut().max_by_key(|m| m.kept_bytes()) else { return gone };
            let own = m.kept_bytes();
            let room = own.saturating_sub(all - MAX_KEPT).max(MAX_KEPT / holders.max(1));
            let mut left = 0;
            for i in std::mem::take(&mut m.kept) {
                if left + i.bytes() <= room {
                    left += i.bytes();
                    m.kept.push(i);
                } else {
                    gone.push(i);
                }
            }
        }
    }

    /// See [`Group::is_there`].
    fn is_there(&self, id: u32, own: u64) -> bool {
        let (mut at, mut own) = (id, own);
        loop {
            let Some(m) = self.members.get(&at).filter(|m| m.document() == own) else { return false };
            let Some(around) = m.around else { return true };
            (at, own) = (around, m.within);
        }
    }
}

/// A document as others see it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Spot {
    pub id: u32,
    pub around: Option<u32>,
    pub name: String,
    /// `None` without a document; else its origin, if it has one that others
    /// can have too.
    pub origin: Option<Option<String>>,
}

/// The documents of a page. Shared by their threads.
pub(crate) struct Group {
    tree: Mutex<Tree>,
    /// The channels of third parties.
    pub strangers: BroadcastGroup,
    clock: AtomicU64,
    /// If the page is in another process.
    mirror: OnceLock<mirror::Mirror>,
}

impl Default for Group {
    fn default() -> Self {
        let mut tree = Tree::default();
        tree.members.insert(TOP, Member::default());
        Group { tree: Mutex::new(tree), strangers: BroadcastGroup::default(), clock: AtomicU64::new(1), mirror: OnceLock::new() }
    }
}

impl Group {
    fn lock(&self) -> MutexGuard<'_, Tree> {
        self.tree.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Tells all documents but `by` that something is different.
    fn stir(&self, mut tree: MutexGuard<'_, Tree>, by: Option<u32>) {
        tree.version += 1;
        let bells: Vec<Bell> = tree.members.iter().filter(|(id, _)| Some(**id) != by).map(|(_, m)| m.bell.clone()).collect();
        drop(tree);
        bells.iter().for_each(Bell::ring);
    }

    pub fn version(&self) -> u64 {
        self.lock().version
    }

    /// What `me` sees: the documents around it, those in `wanted` and around
    /// them, and what is in all of these. Parents come first, siblings are in
    /// order.
    pub fn sight(&self, me: u32, wanted: &BTreeSet<u32>) -> (u64, Vec<Spot>) {
        let tree = self.lock();
        let mut open = BTreeSet::new();
        for start in wanted.iter().copied().chain([me]) {
            let mut at = tree.members.contains_key(&start).then_some(start);
            while let Some(id) = at.filter(|id| open.insert(*id)) {
                at = tree.members.get(&id).and_then(|m| m.around);
            }
        }
        let mut out = Vec::new();
        let mut next = vec![TOP];
        while let Some(id) = next.pop() {
            let Some(m) = tree.members.get(&id) else { continue };
            let origin = m.entered.then(|| m.origin.clone());
            out.push(Spot { id, around: m.around, name: m.name.clone(), origin });
            if open.contains(&id) {
                // One may have begun before its place was known.
                let late = open.iter().filter(|c| !m.children.contains(c));
                let late = late.filter(|c| tree.members.get(c).is_some_and(|c| c.around == Some(id)));
                let mut children: Vec<u32> = m.children.iter().chain(late).copied().collect();
                children.reverse();
                next.extend(children);
            }
        }
        (tree.version, out)
    }

    /// Adds a frame to the document that `around` has now.
    #[cfg(test)]
    pub fn add(&self, around: u32, name: &str) -> u32 {
        let within = self.lock().members.get(&around).map_or(0, Member::document);
        self.add_to(around, within, name)
    }

    /// Adds a frame to the document of `around` with the number `within`.
    pub fn add_to(&self, around: u32, within: u64, name: &str) -> u32 {
        let mut tree = self.lock();
        tree.last += 1;
        let id = tree.last;
        tree.members.insert(id, Member { around: Some(around), within, name: name.to_owned(), ..Member::default() });
        id
    }

    /// Removes a frame with all that is in it. Returns those of them that the browser knows as
    /// frames with extensions.
    pub fn remove(&self, id: u32) -> Vec<u32> {
        let mut tree = self.lock();
        let mut open = vec![id];
        let mut known = Vec::new();
        while let Some(id) = open.pop() {
            if let Some(m) = tree.members.remove(&id) {
                known.extend(m.world.then_some(id));
                open.extend(m.children);
            }
        }
        self.stir(tree, None);
        known
    }

    /// The browser hears now that extensions are in the document of this frame.
    pub fn has_world(&self, id: u32) {
        if let Some(m) = self.lock().members.get_mut(&id) {
            m.world = true;
        }
    }

    /// The document of this frame makes room for another one. Returns whether the browser has
    /// heard of extensions in it.
    pub fn takes_world(&self, id: u32) -> bool {
        self.lock().members.get_mut(&id).is_some_and(|m| std::mem::take(&mut m.world))
    }

    /// The frames of a document, in order. `document` is its number.
    pub fn arrange(&self, id: u32, document: u64, children: Vec<u32>) {
        let mut tree = self.lock();
        if let Some(m) = tree.members.get_mut(&id).filter(|m| m.document() == document && m.children != children) {
            m.children = children;
            self.stir(tree, Some(id));
        }
    }

    pub fn rename(&self, id: u32, name: &str) {
        if let Some(m) = self.lock().members.get_mut(&id).filter(|m| m.name != name) {
            m.name = name.to_owned();
        }
    }

    /// A document has begun: letters go to it from now on. Not to one that comes
    /// late: its frame may be empty by now, or show another one. That is told
    /// by `document`, its number, as both can have the same thread or not.
    pub fn enter(&self, id: u32, document: u64, origin: Option<String>, bell: Bell) {
        let mut tree = self.lock();
        if let Some(m) = tree.members.get_mut(&id).filter(|m| m.document() == document) {
            m.close_box();
            (m.origin, m.bell, m.entered, m.reads) = (origin, bell, true, true);
            self.stir(tree, Some(id));
        }
    }

    /// A frame shows nothing any more.
    pub fn empty(&self, id: u32) {
        let mut tree = self.lock();
        // One that is still waiting for its first document has a box too.
        if let Some(m) = tree.members.get_mut(&id).filter(|m| m.entered || m.mail.is_some()) {
            m.close_box();
            (m.origin, m.entered, m.mail, m.bytes, m.shown, m.kept) = (None, false, None, 0, 0, Vec::new());
            self.stir(tree, None);
        }
    }

    /// What the frame with the box `mail` was to show could not be loaded. As
    /// with a document that says so, its origin is like no other, and there is
    /// nobody in it. The frame goes on, and may show something else later.
    pub fn fail(&self, id: u32, mail: &Arc<Mailbox>) {
        let mut tree = self.lock();
        // It may have been emptied, and begun anew.
        let is_it = |m: &&mut Member| m.mail.as_ref().is_some_and(|own| Arc::ptr_eq(own, mail));
        if let Some(m) = tree.members.get_mut(&id).filter(is_it) {
            m.close_box();
            (m.origin, m.entered) = (None, true);
            self.stir(tree, Some(id));
        }
    }

    /// The origin of a document, as in [`Spot`].
    pub fn origin(&self, id: u32) -> Option<Option<String>> {
        self.lock().members.get(&id).filter(|m| m.entered).map(|m| m.origin.clone())
    }

    /// The document that a path of indices leads to from the page.
    pub fn at(&self, path: impl Iterator<Item = usize>) -> Option<u32> {
        let tree = self.lock();
        let mut id = TOP;
        for i in path {
            id = *tree.members.get(&id)?.children.get(i)?;
        }
        Some(id)
    }

    pub fn name(&self, id: u32) -> String {
        self.lock().members.get(&id).map(|m| m.name.clone()).unwrap_or_default()
    }

    /// Of a document in a frame that this process looks after.
    pub fn mail(&self, id: u32) -> Option<Arc<Mailbox>> {
        self.lock().members.get(&id).and_then(|m| m.mail.clone())
    }

    pub fn set_mail(&self, id: u32, mail: Arc<Mailbox>) {
        if let Some(m) = self.lock().members.get_mut(&id) {
            m.mail = Some(mail);
            (m.bytes, m.shown, m.kept) = (GUESS, 0, Vec::new());
        }
    }

    pub fn set_bytes(&self, id: u32, bytes: usize) {
        if let Some(m) = self.lock().members.get_mut(&id) {
            m.bytes = bytes;
        }
    }

    /// The history of the frame with the box `mail` has changed: it shows
    /// something of `shown` bytes, and can go to what is in `kept`, the closest
    /// first. If that is too much, some frame loses what it kept.
    pub fn keep(&self, id: u32, mail: &Arc<Mailbox>, shown: usize, kept: Vec<Arc<Inline>>) {
        let gone = {
            let tree = &mut *self.lock();
            // One that has ended takes its history along.
            let is_it = |m: &&mut Member| m.mail.as_ref().is_some_and(|own| Arc::ptr_eq(own, mail));
            let Some(m) = tree.members.get_mut(&id).filter(is_it) else { return };
            m.shown = shown;
            let old = std::mem::replace(&mut m.kept, kept);
            (old, tree.make_room())
        };
        // Not while others wait.
        drop(gone);
    }

    /// Includes nested documents even if their parent has already stopped
    /// reading frame updates.
    pub fn may_discard(&self) -> bool {
        let tree = self.lock();
        tree.away.is_none() && tree.members.values().all(|m| m.wishes.is_empty() && m.mail.as_ref().is_none_or(|mail| mail.may_discard()))
    }

    /// Frames with a document, and what they take in bytes.
    pub fn weight(&self) -> (usize, usize) {
        let tree = self.lock();
        let frames = tree.members.values().filter(|m| m.mail.is_some());
        frames.fold((0, 0), |(n, bytes), m| (n + 1, bytes + m.bytes + m.shown + m.kept_bytes()))
    }

    pub fn ring(&self, id: u32) {
        let bell = self.lock().members.get(&id).map(|m| m.bell.clone());
        if let Some(bell) = bell {
            bell.ring();
        }
    }

    pub fn has_letters(&self, id: u32) -> bool {
        self.lock().members.get(&id).is_some_and(|m| !m.inbox.is_empty())
    }

    /// Whether a letter has not been read yet.
    pub fn is_writing(&self) -> bool {
        self.lock().members.values().any(|m| !m.inbox.is_empty() || !m.passing.is_empty())
    }

    /// Puts a letter into the box of `to`. Returns whether there was room.
    pub fn post(&self, to: u32, letter: Letter) -> bool {
        let letter = match self.mirror.get() {
            Some(mirror) => match mirror.pass(to, letter) {
                Ok(sent) => return sent,
                Err(letter) => letter,
            },
            None => letter,
        };
        if self.lock().members.get(&to).is_some_and(|m| m.foreign) {
            return self.pass_on(to, letter);
        }
        {
            let mut tree = self.lock();
            // Nobody reads those to a frame without a document.
            let Some(m) = tree.members.get_mut(&to).filter(|m| to == TOP || m.reads && m.mail.is_some()) else { return true };
            let bytes = m.inbox_bytes + letter.text.len();
            if m.inbox.len() >= MAX_LETTERS || bytes > MAX_LETTER_BYTES {
                return false;
            }
            m.inbox_bytes = bytes;
            m.inbox.push_back(letter);
        }
        self.ring(to);
        true
    }

    /// The letters to a document. Those that are meant for another origin than
    /// it has now are lost. The one before does not get them.
    pub fn letters(&self, id: u32, document: u64) -> Vec<Letter> {
        let mut tree = self.lock();
        let Some(m) = tree.members.get_mut(&id).filter(|m| m.document() == document && !m.inbox.is_empty()) else { return Vec::new() };
        m.inbox_bytes = 0;
        let own = m.origin.clone();
        let mine = |l: &Letter| l.target == "*" || own.as_ref() == Some(&l.target);
        std::mem::take(&mut m.inbox).into_iter().filter(mine).collect()
    }

    // ----- questions of script -----

    pub fn around(&self, id: u32) -> Option<u32> {
        let tree = self.lock();
        // The page is in itself.
        tree.members.get(&id).map(|m| m.around.unwrap_or(id))
    }

    /// The frame of a document that has this name.
    pub fn named(&self, id: u32, name: &str) -> Option<u32> {
        let tree = self.lock();
        let children = &tree.members.get(&id)?.children;
        children.iter().copied().find(|c| tree.members.get(c).is_some_and(|m| m.name == name))
    }

    /// The frame that a link in `from` means by a name: in it, or else
    /// anywhere on the page.
    pub fn find(&self, from: u32, name: &str) -> Option<u32> {
        let own = self.named(from, name);
        own.or_else(|| self.lock().members.iter().find(|(_, m)| !name.is_empty() && m.name == name).map(|(id, _)| *id))
    }

    /// Puts what is asked of frames in order, whoever asks: a later question has
    /// a higher number.
    pub fn tick(&self) -> u64 {
        self.clock.fetch_add(1, Ordering::Relaxed)
    }

    /// Whether `from` may have `to`, a frame, show something else: a document
    /// around it may, and unless it is `boxed` by a sandbox, one of the same
    /// origin as the frame or one of those. See [`Asker`](super::Asker).
    pub fn may_lead(&self, from: u32, to: u32, boxed: bool) -> bool {
        let tree = self.lock();
        let Some(asker) = tree.members.get(&from) else { return false };
        let mut at = tree.members.get(&to).and_then(|m| m.around);
        let same = |m: &Member| !boxed && m.origin.is_some() && m.origin == asker.origin;
        if tree.members.get(&to).is_some_and(same) {
            return true;
        }
        while let Some(id) = at {
            let Some(m) = tree.members.get(&id) else { return false };
            if id == from || same(m) {
                return true;
            }
            at = m.around;
        }
        false
    }

    /// The document of `to`, a frame, that the one of `from` with the number
    /// `own` is, or is somewhere in; 0 if that is not there any more. `None` if
    /// `from` is outside of the frame.
    pub fn inside(&self, from: u32, own: u64, to: u32) -> Option<u64> {
        let tree = self.lock();
        let document = |id| tree.members.get(&id).map_or(0, Member::document);
        let (mut at, mut lives) = (from, document(from) == own);
        while at != to {
            let Some(m) = tree.members.get(&at) else { return Some(0) };
            let around = m.around?;
            lives &= m.within == document(around);
            at = around;
        }
        Some(if lives { document(to) } else { 0 })
    }

    /// Leads a frame elsewhere. The document around it decides anew what its
    /// element and policies allow. Only the last wish counts, and none of a
    /// document that is gone, see [`Wish::by`].
    pub fn ask(&self, id: u32, wish: Wish) {
        let around = {
            let mut tree = self.lock();
            let Some(m) = tree.members.get_mut(&id) else { return };
            let gone = wish.by.is_some_and(|by| by != m.document());
            let same = |w: &Wish| w.by.is_some() == wish.by.is_some();
            if gone || m.wishes.iter().any(|w| same(w) && w.at > wish.at) {
                return;
            }
            m.wishes.retain(|w| !same(w));
            m.wishes.push(wish);
            m.around
        };
        if let Some(around) = around {
            self.ring(around);
        }
    }

    /// Whether a document, by its number, has led its own frame elsewhere since
    /// `at`, and the document around it has not seen to that yet.
    pub fn is_led(&self, id: u32, document: u64, at: u64) -> bool {
        self.lock().members.get(&id).is_some_and(|m| m.wishes.iter().any(|w| w.by == Some(document) && w.at > at))
    }

    /// Whether a frame in the document `around` is to be led elsewhere.
    pub fn is_asking(&self, around: u32) -> bool {
        self.lock().members.values().any(|m| !m.wishes.is_empty() && m.around == Some(around))
    }

    /// Takes where the frames in the document `around` are led, the last wish at
    /// the end.
    pub fn wishes(&self, around: u32) -> Vec<(u32, Wish)> {
        let mut tree = self.lock();
        let own = tree.members.iter_mut().filter(|(_, m)| m.around == Some(around));
        let mut all: Vec<(u32, Wish)> = own.flat_map(|(id, m)| m.wishes.drain(..).map(|w| (*id, w))).collect();
        all.sort_by_key(|w| w.1.at);
        all
    }

    /// Whether the document of `id` with the number `own` is on the page, and all
    /// that are around it.
    pub fn is_there(&self, id: u32, own: u64) -> bool {
        self.lock().is_there(id, own)
    }

    /// The document of `from` with the number `own` leads the page itself
    /// elsewhere, if it is still there.
    pub fn leave(&self, from: u32, own: u64, to: Navigation) {
        {
            let mut tree = self.lock();
            if !tree.is_there(from, own) {
                return;
            }
            tree.away = Some(to);
        }
        self.ring(TOP);
    }

    pub fn is_leaving(&self) -> bool {
        self.lock().away.is_some()
    }

    pub fn take_away(&self) -> Option<Navigation> {
        self.lock().away.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn letter(from: u32, target: &str) -> Letter {
        Letter { from, origin: String::new(), target: target.into(), port: None, text: "1".into() }
    }

    #[test]
    fn nested_frames_must_agree_to_discard() {
        use crate::frames::mail::Status;

        let g = Group::default();
        let outer = g.add(TOP, "");
        let inner = g.add(outer, "");
        let mail = Arc::new(Mailbox::new(Arc::default(), TOP));
        g.set_mail(inner, mail.clone());
        mail.set_document(1);
        assert!(!g.may_discard());
        let stopped = Status { frozen: true, ..Status::default() };
        mail.set_status(Status { held: true, ..stopped });
        assert!(!g.may_discard());
        mail.set_status(stopped);
        assert!(g.may_discard());
        mail.set_status(Status::default());
        assert!(!g.may_discard());
        mail.set_far(Some(2));
        assert!(g.may_discard(), "the browser checks that process separately");
    }

    #[test]
    fn who_is_where() {
        let g = Group::default();
        let (a, b) = (g.add(TOP, "a"), g.add(TOP, "b"));
        let inner = g.add(a, "x");
        g.arrange(TOP, 0, vec![b, a]);
        g.arrange(a, 0, vec![inner]);
        let ids = |me, wanted: &[u32]| {
            g.sight(me, &wanted.iter().copied().collect()).1.iter().map(|s| s.id).collect::<Vec<_>>()
        };
        assert_eq!((ids(TOP, &[]), ids(b, &[]), ids(inner, &[])), (vec![TOP, b, a], vec![TOP, b, a], vec![TOP, b, a, inner]));
        assert_eq!(ids(b, &[inner]), [TOP, b, a, inner]);
        let before = g.version();
        g.arrange(TOP, 0, vec![b, a]);
        assert_eq!(g.version(), before);
        assert_eq!((g.around(inner), g.around(a), g.around(TOP)), (Some(a), Some(TOP), Some(TOP)));
        assert_eq!((g.named(TOP, "a"), g.named(TOP, "x"), g.find(TOP, "x")), (Some(a), None, Some(inner)));
        g.has_world(inner);
        g.has_world(b);
        assert!(g.takes_world(b) && !g.takes_world(b));
        assert_eq!(g.remove(a), [inner]);
        assert_eq!(ids(inner, &[]), [TOP]);
        assert_eq!(ids(TOP, &[]), [TOP, b]);
        assert!(g.version() > before);
    }

    #[test]
    fn letters_reach_the_origin_they_are_for() {
        let g = Group::default();
        g.enter(TOP, 0, Some("https://a.test".into()), Bell::default());
        for target in ["*", "https://a.test", "https://b.test", "null"] {
            assert!(g.post(TOP, letter(1, target)));
        }
        assert_eq!(g.letters(TOP, 0).len(), 2);
        g.enter(TOP, 0, None, Bell::default());
        g.post(TOP, letter(1, "null"));
        assert!(g.letters(TOP, 0).is_empty(), "an opaque origin has no name");
        assert!(!(0..=MAX_LETTERS).all(|_| g.post(TOP, letter(1, "*"))));
    }

    /// Nobody waits for letters that are not read.
    #[test]
    fn letters_to_nobody_are_lost() {
        let g = Group::default();
        let show = |id| {
            let mail = Arc::new(Mailbox::new(Arc::default(), TOP));
            g.set_mail(id, mail.clone());
            mail
        };
        let a = g.add(TOP, "");
        let origin = || Some("https://a.test".to_owned());
        let writes = || {
            assert!(g.post(a, letter(TOP, "*")));
            g.is_writing()
        };
        assert!(!writes(), "without a frame");
        let first = show(a);
        assert!(!writes(), "the first answer has no content, or is not there yet");
        g.enter(a, 0, origin(), Bell::default());
        assert!(writes());
        g.fail(a, &first);
        assert_eq!((g.is_writing(), writes(), g.origin(a), g.weight().0), (false, false, Some(None), 1));
        // Something else is shown there.
        g.enter(a, 0, origin(), Bell::default());
        assert!(writes() && g.letters(a, 0).len() == 1 && writes());
        g.empty(a);
        assert_eq!((g.is_writing(), writes(), g.origin(a), g.weight().0), (false, false, None, 0));
        // Emptied while it waits.
        show(a);
        g.empty(a);
        assert_eq!(g.weight().0, 0);
        // What becomes of the old request is nothing to the new frame.
        show(a);
        g.enter(a, 0, origin(), Bell::default());
        g.fail(a, &first);
        assert_eq!((g.origin(a), writes()), (Some(origin()), true));
    }

    /// The thread of a frame may still be about to begin a document when the
    /// frame is emptied, or shows something else already.
    #[test]
    fn who_comes_late_does_not_enter() {
        let g = Group::default();
        let a = g.add(TOP, "");
        let show = |document| {
            let mail = Arc::new(Mailbox::new(Arc::default(), TOP));
            mail.set_document(document);
            g.set_mail(a, mail.clone());
            mail
        };
        g.arrange(TOP, 0, vec![a]);
        let enter = |document, origin: &str| g.enter(a, document, Some(origin.into()), Bell::default());
        let old = show(5);
        old.end();
        enter(5, "old");
        assert_eq!(g.origin(a), None, "it has ended");
        g.empty(a);
        enter(5, "old");
        assert_eq!(g.origin(a), None, "the frame is empty");
        let new = show(6);
        enter(5, "old");
        assert_eq!(g.origin(a), None, "somebody else is to come");
        enter(6, "new");
        enter(5, "old");
        assert_eq!(g.origin(a), Some(Some("new".into())));
        assert!(g.post(a, letter(TOP, "new")) && g.letters(a, 5).is_empty());
        g.arrange(a, 5, vec![9]);
        assert!(g.at([0, 0].into_iter()).is_none());
        assert_eq!(g.letters(a, 6).len(), 1);
        // The same thread goes on with the next one.
        new.set_document(7);
        enter(7, "next");
        assert_eq!(g.origin(a), Some(Some("next".into())));
    }

    /// Whoever was in a document has nothing to say when that is gone, and does
    /// not get in the way of others.
    #[test]
    fn wishes_end_with_their_document() {
        let g = Group::default();
        let show = |id, document| {
            let mail = Arc::new(Mailbox::new(Arc::default(), TOP));
            mail.set_document(document);
            g.set_mail(id, mail.clone());
            mail
        };
        let a = g.add(TOP, "");
        let first = show(a, 5);
        let inner = g.add(a, "");
        show(inner, 6);
        let asks = |by| g.ask(a, Wish { to: Navigation::default(), inline: None, maker: None, step: super::super::Step::New, at: g.tick(), by });
        let left = || g.wishes(TOP).iter().map(|w| w.1.by).collect::<Vec<_>>();
        assert_eq!((g.inside(a, 5, a), g.inside(inner, 6, a), g.inside(TOP, 0, a), g.inside(a, 5, inner)), (Some(5), Some(5), None, None));
        let before = g.tick();
        asks(None);
        assert!(!g.is_led(a, 5, before), "others have");
        asks(Some(5));
        assert!(g.is_asking(TOP) && g.is_led(a, 5, before));
        assert!(!g.is_led(a, 5, g.tick()) && !g.is_led(a, 7, before) && !g.is_led(inner, 6, before));
        assert_eq!(left(), [None, Some(5)]);
        assert!(!g.is_asking(TOP) && !g.is_led(a, 5, before));
        // The next document of the same frame.
        first.set_document(7);
        assert_eq!((g.inside(a, 7, a), g.inside(a, 5, a), g.inside(inner, 6, a), g.inside(inner, 6, inner)), (Some(7), Some(0), Some(0), Some(6)));
        asks(None);
        asks(Some(5));
        assert_eq!(left(), [None]);
        first.end();
        assert_eq!((g.inside(a, 7, a), g.inside(inner, 6, a)), (Some(0), Some(0)));
        show(a, 8);
        asks(Some(7));
        g.remove(a);
        assert_eq!((left().len(), g.inside(a, 8, a), g.inside(inner, 6, a)), (0, Some(0), Some(0)));
    }

    /// All that is kept counts. Who keeps most makes room for the others, what is
    /// furthest away first.
    #[test]
    fn what_histories_hold_is_shared() {
        const PART: usize = MAX_KEPT / 8;
        let g = Group::default();
        let show = |id| {
            let mail = Arc::new(Mailbox::new(Arc::default(), TOP));
            g.set_mail(id, mail.clone());
            mail
        };
        let (a, b, c) = (g.add(TOP, ""), g.add(TOP, ""), g.add(TOP, ""));
        let (first, second, third) = (show(a), show(b), show(c));
        // Which of them are there afterwards is seen from outside.
        let keep = |id, mail, shown, sizes: &[usize]| {
            let url = lean_style::Url::parse("http://a.test/").unwrap();
            let all: Vec<_> = sizes.iter().map(|n| Arc::new(Inline::Srcdoc("x".repeat(*n), url.clone()))).collect();
            let seen: Vec<_> = all.iter().map(Arc::downgrade).collect();
            g.keep(id, mail, shown, all);
            seen
        };
        let there = |seen: &[std::sync::Weak<Inline>]| seen.iter().map(|w| w.upgrade().is_some()).collect::<Vec<_>>();
        let holds = |bytes| g.weight().1 == 3 * GUESS + bytes;
        let hog = keep(a, &first, 7 * MAX_KEPT, &[6 * PART, PART, PART]);
        assert_eq!(there(&hog), [true; 3]);
        assert!(holds(8 * MAX_KEPT), "what is shown takes no room of the others, but counts");
        let small = keep(b, &second, 0, &[PART]);
        assert_eq!((there(&hog), there(&small)), (vec![true, true, false], vec![true]));
        // A large one close by does not take the place of a small one.
        let more = keep(c, &third, 0, &[2 * PART]);
        assert_eq!((there(&hog), there(&small), there(&more)), (vec![false, true, false], vec![true], vec![true]));
        assert!(holds(7 * MAX_KEPT + 4 * PART));
        // Too much for anybody.
        let huge = keep(c, &third, 0, &[MAX_KEPT + 1, PART]);
        assert_eq!((there(&huge), there(&more), there(&small)), (vec![false, true], vec![false], vec![true]));
        // The next one in the same place.
        let next = show(c);
        assert_eq!((there(&huge), there(&keep(c, &third, 5, &[1])), there(&keep(c, &next, 0, &[1]))), (vec![false; 2], vec![false], vec![true]));
        g.empty(a);
        assert_eq!((there(&hog), there(&keep(a, &first, 5, &[5]))), (vec![false; 3], vec![false]));
        assert_eq!(g.weight(), (2, 2 * GUESS + PART + 1));
    }

    /// Only who is on the page leads it elsewhere.
    #[test]
    fn who_is_gone_does_not_lead_the_page() {
        let g = Group::default();
        let show = |id, document| {
            let mail = Arc::new(Mailbox::new(Arc::default(), TOP));
            mail.set_document(document);
            g.set_mail(id, mail.clone());
            mail
        };
        let leads = |id, own| {
            g.leave(id, own, Navigation::default());
            g.take_away().is_some()
        };
        let a = g.add(TOP, "");
        let outer = show(a, 5);
        let inner = g.add(a, "");
        show(inner, 6);
        assert!(g.is_there(TOP, 0) && leads(a, 5) && leads(inner, 6));
        assert!(!leads(inner, 4), "the one before");
        outer.set_document(7);
        assert!(leads(a, 7) && !leads(a, 5) && !leads(inner, 6), "the one around it has gone");
        outer.end();
        assert!(!leads(a, 7));
        g.remove(a);
        assert!(!leads(a, 7) && !leads(inner, 6));
    }

    #[test]
    fn who_leads_whom() {
        let g = Group::default();
        let (a, b) = (g.add(TOP, ""), g.add(TOP, ""));
        let inner = g.add(a, "");
        let enter = |id, origin: &str| g.enter(id, 0, Some(origin.into()), Bell::default());
        enter(TOP, "t");
        enter(a, "a");
        enter(b, "b");
        enter(inner, "c");
        assert!([true, false].iter().all(|&boxed| g.may_lead(TOP, inner, boxed) && g.may_lead(a, inner, boxed)));
        assert!(g.may_lead(inner, inner, false));
        assert!(!g.may_lead(b, inner, false) && !g.may_lead(inner, a, false) && !g.may_lead(a, b, false));
        enter(b, "a");
        assert!(g.may_lead(b, inner, false) && g.may_lead(a, b, false));
        assert!(!g.may_lead(b, inner, true) && !g.may_lead(a, b, true));
    }
}
