//! All documents of a page: who is in whom, and what they send each other.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use lean_js::BroadcastGroup;
use lean_net::MemoryCookieJar;

use super::mail::Mailbox;
use crate::script_host::Bell;
use crate::session::Navigation;

/// Letters that a document has not read yet, and their bytes.
const MAX_LETTERS: usize = 2000;
const MAX_LETTER_BYTES: usize = 32 << 20;
/// What a frame counts for before it has told what it takes.
const GUESS: usize = 2 << 20;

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
    /// In the order of the elements.
    children: Vec<u32>,
    name: String,
    /// `None` if it is like no other.
    origin: Option<String>,
    bell: Bell,
    inbox: VecDeque<Letter>,
    inbox_bytes: usize,
    mail: Option<Arc<Mailbox>>,
    bytes: usize,
}

#[derive(Default)]
struct Tree {
    last: u32,
    members: BTreeMap<u32, Member>,
    /// Where a frame leads the page.
    away: Option<Navigation>,
}

/// The documents of a page. Shared by their threads.
pub(crate) struct Group {
    tree: Mutex<Tree>,
    /// The cookies of third parties.
    pub jar: Arc<MemoryCookieJar>,
    /// The channels of third parties.
    pub strangers: BroadcastGroup,
}

impl Default for Group {
    fn default() -> Self {
        let mut tree = Tree::default();
        tree.members.insert(TOP, Member::default());
        Group { tree: Mutex::new(tree), jar: Arc::default(), strangers: BroadcastGroup::default() }
    }
}

impl Group {
    fn lock(&self) -> MutexGuard<'_, Tree> {
        self.tree.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Adds a frame to the document `around`.
    pub fn add(&self, around: u32, name: &str) -> u32 {
        let mut tree = self.lock();
        tree.last += 1;
        let id = tree.last;
        tree.members.insert(id, Member { around: Some(around), name: name.to_owned(), ..Member::default() });
        id
    }

    /// Removes a frame with all that is in it.
    pub fn remove(&self, id: u32) {
        let mut tree = self.lock();
        let mut open = vec![id];
        while let Some(id) = open.pop() {
            if let Some(m) = tree.members.remove(&id) {
                open.extend(m.children);
            }
        }
    }

    /// The frames of a document, in order.
    pub fn arrange(&self, id: u32, children: Vec<u32>) {
        if let Some(m) = self.lock().members.get_mut(&id) {
            m.children = children;
        }
    }

    pub fn rename(&self, id: u32, name: &str) {
        if let Some(m) = self.lock().members.get_mut(&id).filter(|m| m.name != name) {
            m.name = name.to_owned();
        }
    }

    /// A document has begun: letters go to it from now on.
    pub fn enter(&self, id: u32, origin: Option<String>, bell: Bell) {
        if let Some(m) = self.lock().members.get_mut(&id) {
            (m.origin, m.bell) = (origin, bell);
            m.inbox.clear();
            m.inbox_bytes = 0;
        }
    }

    pub fn name(&self, id: u32) -> String {
        self.lock().members.get(&id).map(|m| m.name.clone()).unwrap_or_default()
    }

    pub fn mail(&self, id: u32) -> Option<Arc<Mailbox>> {
        self.lock().members.get(&id)?.mail.clone()
    }

    pub fn set_mail(&self, id: u32, mail: Arc<Mailbox>) {
        if let Some(m) = self.lock().members.get_mut(&id) {
            m.mail = Some(mail);
            m.bytes = GUESS;
        }
    }

    pub fn set_bytes(&self, id: u32, bytes: usize) {
        if let Some(m) = self.lock().members.get_mut(&id) {
            m.bytes = bytes;
        }
    }

    /// Frames with a document, and what they take in bytes.
    pub fn weight(&self) -> (usize, usize) {
        let tree = self.lock();
        let frames = tree.members.values().filter(|m| m.mail.is_some());
        frames.fold((0, 0), |(n, bytes), m| (n + 1, bytes + m.bytes))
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
        self.lock().members.values().any(|m| !m.inbox.is_empty())
    }

    /// Puts a letter into the box of `to`. Returns whether there was room.
    pub fn post(&self, to: u32, letter: Letter) -> bool {
        {
            let mut tree = self.lock();
            // Nobody reads those to a frame without a document.
            let Some(m) = tree.members.get_mut(&to).filter(|m| to == TOP || m.mail.is_some()) else { return true };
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
    /// it has now are lost.
    pub fn letters(&self, id: u32) -> Vec<Letter> {
        let mut tree = self.lock();
        let Some(m) = tree.members.get_mut(&id).filter(|m| !m.inbox.is_empty()) else { return Vec::new() };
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

    pub fn exists(&self, id: u32) -> bool {
        self.lock().members.contains_key(&id)
    }

    pub fn count(&self, id: u32) -> usize {
        self.lock().members.get(&id).map_or(0, |m| m.children.len())
    }

    pub fn nth(&self, id: u32, n: usize) -> Option<u32> {
        self.lock().members.get(&id)?.children.get(n).copied()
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

    /// Whether `from` may have `to` show something else: a document around it
    /// may, and one of the same origin as one of those.
    pub fn may_lead(&self, from: u32, to: u32) -> bool {
        let tree = self.lock();
        let Some(asker) = tree.members.get(&from) else { return false };
        let mut at = tree.members.get(&to).and_then(|m| m.around);
        let same = |m: &Member| m.origin.is_some() && m.origin == asker.origin;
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

    /// Leads the page itself elsewhere.
    pub fn leave(&self, to: Navigation) {
        self.lock().away = Some(to);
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
    fn who_is_where() {
        let g = Group::default();
        let (a, b) = (g.add(TOP, "a"), g.add(TOP, "b"));
        let inner = g.add(a, "x");
        g.arrange(TOP, vec![b, a]);
        g.arrange(a, vec![inner]);
        assert_eq!((g.count(TOP), g.nth(TOP, 0), g.nth(TOP, 2)), (2, Some(b), None));
        assert_eq!((g.around(inner), g.around(a), g.around(TOP)), (Some(a), Some(TOP), Some(TOP)));
        assert_eq!((g.named(TOP, "a"), g.named(TOP, "x"), g.find(TOP, "x")), (Some(a), None, Some(inner)));
        g.remove(a);
        assert!(!g.exists(inner) && !g.exists(a) && g.exists(b));
    }

    #[test]
    fn letters_reach_the_origin_they_are_for() {
        let g = Group::default();
        g.enter(TOP, Some("https://a.test".into()), Bell::default());
        for target in ["*", "https://a.test", "https://b.test", "null"] {
            assert!(g.post(TOP, letter(1, target)));
        }
        assert_eq!(g.letters(TOP).len(), 2);
        g.enter(TOP, None, Bell::default());
        g.post(TOP, letter(1, "null"));
        assert!(g.letters(TOP).is_empty(), "an opaque origin has no name");
        assert!(!(0..=MAX_LETTERS).all(|_| g.post(TOP, letter(1, "*"))));
    }

    #[test]
    fn who_leads_whom() {
        let g = Group::default();
        let (a, b) = (g.add(TOP, ""), g.add(TOP, ""));
        let inner = g.add(a, "");
        let enter = |id, origin: &str| g.enter(id, Some(origin.into()), Bell::default());
        enter(TOP, "t");
        enter(a, "a");
        enter(b, "b");
        enter(inner, "c");
        assert!(g.may_lead(TOP, inner) && g.may_lead(a, inner) && g.may_lead(inner, inner));
        assert!(!g.may_lead(b, inner) && !g.may_lead(inner, a) && !g.may_lead(a, b));
        enter(b, "a");
        assert!(g.may_lead(b, inner) && g.may_lead(a, b));
    }
}
