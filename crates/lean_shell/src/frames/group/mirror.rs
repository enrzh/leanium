//! The documents around a frame whose page is in another process, see
//! `lean_ipc::far_frame`. The group of such a frame has them as members without a
//! mailbox, with the numbers that they have on their page; what is written to them
//! goes to the browser. Members of this process have numbers of its own block, see
//! `lean_ipc::far_frame::block`. A page in turn has the documents in its far frames as
//! members, without more than their origins.

use std::ops::Range;

use super::*;

/// The first number of a document that is not of the process of the page.
const OWN: u32 = 1 << 30;

/// Who is not here.
pub(super) struct Mirror {
    /// The frame that is here.
    me: u32,
    /// The numbers of the frames in it.
    own: Range<u32>,
    /// Takes a letter to somebody else. Returns whether there was room.
    post: Box<dyn Fn(u32, Letter) -> bool + Send + Sync>,
}

impl Mirror {
    /// Whether a member is in this process.
    fn has(&self, id: u32) -> bool {
        id == self.me || self.is_own(id)
    }

    fn is_own(&self, id: u32) -> bool {
        self.own.contains(&id)
    }

    /// Passes a letter on that is for somebody else, else returns it.
    pub fn pass(&self, to: u32, letter: Letter) -> Result<bool, Letter> {
        if self.has(to) { Err(letter) } else { Ok((self.post)(to, letter)) }
    }
}

impl Group {
    /// The group of the frame `me` of a page in another process. The frames in it get
    /// numbers of `own`. `bell` rings when what is around it has something to do about
    /// the frame.
    pub fn of_far(me: u32, own: Range<u32>, bell: Bell, post: impl Fn(u32, Letter) -> bool + Send + Sync + 'static) -> Group {
        let group = Group::default();
        {
            let mut tree = group.lock();
            tree.last = own.start;
            tree.members.insert(me, Member { around: Some(TOP), ..Member::default() });
            if let Some(top) = tree.members.get_mut(&TOP) {
                top.children = vec![me];
                top.bell = bell;
            }
        }
        let _ = group.mirror.set(Mirror { me, own, post: Box::new(post) });
        group
    }

    /// All documents of the page are these now, each after the one that it is in.
    pub fn reflect(&self, all: Vec<Spot>) {
        let Some(mirror) = self.mirror.get() else { return };
        let mut tree = self.lock();
        let seen = tree.graft(all, |id| mirror.is_own(id), Some(mirror.me));
        tree.members.retain(|id, _| *id == TOP || mirror.has(*id) || seen.contains(id));
        let around = tree.members.get(&mirror.me).and_then(|m| m.around).filter(|a| tree.members.contains_key(a)).unwrap_or(TOP);
        let bell = tree.members.get(&TOP).map(|top| top.bell.clone()).unwrap_or_default();
        if let Some(me) = tree.members.get_mut(&mirror.me) {
            me.around = Some(around);
        }
        // What is asked of the document around is done where the bell rings.
        if let Some(m) = tree.members.get_mut(&around) {
            m.bell = bell;
            // Until it is told of its end, the frame stays.
            if !m.children.contains(&mirror.me) {
                m.children.push(mirror.me);
            }
        }
        let left: BTreeSet<u32> = tree.members.keys().copied().collect();
        tree.members.values_mut().for_each(|m| m.children.retain(|c| left.contains(c)));
        self.stir(tree, Some(TOP));
    }

    /// Notes by which number the browser knows the document of a member.
    pub fn number(&self, id: u32, number: Option<u32>) {
        if let Some(m) = self.lock().members.get_mut(&id) {
            m.number = number;
        }
    }

    /// See [`number`](Self::number).
    pub fn number_of(&self, id: u32) -> Option<u32> {
        self.lock().members.get(&id).and_then(|m| m.number)
    }

    /// The documents that this process shows, each after the one that it is in: a page
    /// with its frames, or what is in a far frame without that.
    pub fn own(&self) -> Vec<Spot> {
        let tree = self.lock();
        let root = self.mirror.get().map_or(TOP, |m| m.me);
        let (mut out, mut next) = (Vec::new(), vec![root]);
        while let Some(id) = next.pop() {
            let Some(m) = tree.members.get(&id).filter(|m| !m.foreign) else { continue };
            if id != root || root == TOP {
                out.push(Spot { id, around: m.around, name: m.name.clone(), origin: m.entered.then(|| m.origin.clone()) });
            }
            next.extend(m.children.iter().rev().copied());
        }
        out
    }

    /// Whether the page is in another process.
    pub fn is_far(&self) -> bool {
        self.mirror.get().is_some()
    }

    /// Whether a frame is in the page itself, or in a far frame itself. Only where
    /// these are is known to the browser.
    pub fn is_outermost(&self, id: u32) -> bool {
        self.lock().members.get(&id).is_some_and(|m| m.around == Some(self.mirror.get().map_or(TOP, |m| m.me)))
    }

    /// These documents are in the far frame `me` of this page now. `document` is the
    /// number of its stand-in.
    pub fn put_into(&self, me: u32, document: u64, all: Vec<Spot>) {
        let mut tree = self.lock();
        if tree.members.get(&me).is_none_or(|m| m.document() != document) {
            return;
        }
        let mut old = tree.members.get(&me).map(|m| m.children.clone()).unwrap_or_default();
        let mut at = 0;
        while let Some(id) = old.get(at).copied() {
            old.extend(tree.members.get(&id).into_iter().flat_map(|m| m.children.iter().copied()));
            at += 1;
        }
        let seen = tree.graft(all, |id| id < OWN, None);
        old.iter().filter(|id| !seen.contains(id)).for_each(|id| drop(tree.members.remove(id)));
        if seen.is_empty() {
            if let Some(m) = tree.members.get_mut(&me) {
                m.children.clear();
            }
        }
        self.stir(tree, Some(me));
    }

    /// Leaves a letter for a document in a far frame with the stand-in of that.
    pub(super) fn pass_on(&self, to: u32, letter: Letter) -> bool {
        let stand = {
            let mut tree = self.lock();
            let mut at = to;
            while let Some(around) = tree.members.get(&at).filter(|m| m.foreign).and_then(|m| m.around) {
                at = around;
            }
            let Some(m) = tree.members.get_mut(&at).filter(|m| !m.foreign) else { return true };
            let bytes: usize = m.passing.iter().map(|(_, l)| l.text.len()).sum();
            if m.passing.len() >= MAX_LETTERS || bytes + letter.text.len() > MAX_LETTER_BYTES {
                return false;
            }
            m.passing.push((to, letter));
            at
        };
        self.ring(stand);
        true
    }

    /// Takes what was left for documents in the far frame `me`.
    pub fn take_passing(&self, me: u32) -> Vec<(u32, Letter)> {
        self.lock().members.get_mut(&me).map(|m| std::mem::take(&mut m.passing)).unwrap_or_default()
    }
}

impl Tree {
    /// Puts documents of other processes where `all` says, and returns which. `own` are
    /// those of this process: they stay as they are, but for the place of `me`.
    fn graft(&mut self, all: Vec<Spot>, own: impl Fn(u32) -> bool, me: Option<u32>) -> BTreeSet<u32> {
        let mut seen = BTreeSet::new();
        let mut children: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
        for spot in all {
            let is_me = me == Some(spot.id);
            if own(spot.id) && !is_me || seen.contains(&spot.id) {
                continue;
            }
            if spot.id != TOP {
                // So nothing is ever in itself.
                let is_there = |a: &u32| Some(*a) != me && (seen.contains(a) || own(*a) && self.members.contains_key(a));
                let Some(around) = spot.around.filter(is_there) else { continue };
                let within = self.members.get(&around).map_or(0, Member::document);
                children.entry(around).or_default().push(spot.id);
                let member = self.members.entry(spot.id).or_default();
                (member.around, member.within) = (Some(around), within);
            }
            seen.insert(spot.id);
            let member = self.members.entry(spot.id).or_default();
            member.name = spot.name;
            // What this process shows itself it knows better.
            if !is_me {
                (member.foreign, member.entered, member.origin) = (true, spot.origin.is_some(), spot.origin.flatten());
            }
        }
        for id in seen.iter().filter(|id| Some(**id) != me) {
            if let Some(member) = self.members.get_mut(id) {
                member.children = children.remove(id).unwrap_or_default();
            }
        }
        // Those in stand-ins of this process.
        for (id, inner) in children {
            if let Some(member) = self.members.get_mut(&id) {
                member.children = inner;
            }
        }
        seen
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEN: Range<u32> = OWN + 10..OWN + 20;

    fn spot(id: u32, around: u32, origin: Option<Option<&str>>) -> Spot {
        Spot { id, around: (id != TOP).then_some(around), name: format!("n{id}"), origin: origin.map(|o| o.map(str::to_owned)) }
    }

    fn letter(text: &str) -> Letter {
        Letter { from: 7, origin: String::new(), target: "*".into(), port: None, text: text.into() }
    }

    fn ids(g: &Group, me: u32, wanted: &[u32]) -> Vec<u32> {
        g.sight(me, &wanted.iter().copied().collect()).1.iter().map(|s| s.id).collect()
    }

    #[test]
    fn who_is_elsewhere_is_seen_and_written_to() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let to = sent.clone();
        let group = Group::of_far(7, TEN, Bell::default(), move |id, letter: Letter| {
            to.lock().unwrap().push((id, letter.text));
            true
        });
        let page = || vec![spot(TOP, TOP, Some(Some("https://a.test"))), spot(3, TOP, Some(None)), spot(7, TOP, None)];
        group.reflect(page());
        assert_eq!(ids(&group, 7, &[]), [TOP, 3, 7]);
        assert_eq!((group.origin(TOP), group.origin(3)), (Some(Some("https://a.test".into())), Some(None)));
        assert_eq!((group.around(7), group.name(7).as_str()), (Some(TOP), "n7"));
        assert!(group.post(TOP, letter("up")) && group.post(3, letter("aside")));
        assert_eq!(*sent.lock().unwrap(), [(TOP, "up".to_owned()), (3, "aside".to_owned())]);
        assert!(!group.is_writing());
        // A frame in it is here.
        let inner = group.add(7, "");
        group.arrange(7, 0, vec![inner]);
        assert!(TEN.contains(&inner) && group.post(inner, letter("in")) && sent.lock().unwrap().len() == 2);
        assert_eq!(group.own().iter().map(|s| (s.id, s.around)).collect::<Vec<_>>(), [(inner, Some(7))]);
        // What another process has in that one, in turn, is not.
        let deep = OWN + 40;
        group.reflect(page().into_iter().chain([spot(inner, 7, None), spot(deep, inner, Some(None))]).collect());
        assert_eq!((ids(&group, 7, &[inner]), group.own().len()), (vec![TOP, 3, 7, inner, deep], 1));
        assert!(group.post(deep, letter("deep")) && sent.lock().unwrap().len() == 3);
        group.reflect(vec![spot(TOP, TOP, Some(None))]);
        assert_eq!(ids(&group, 7, &[inner]), [TOP, 7, inner]);
        // It is in another far frame.
        group.reflect(vec![spot(TOP, TOP, None), spot(3, TOP, None), spot(OWN, 3, None), spot(7, OWN, None)]);
        assert_eq!((ids(&group, 7, &[]), group.around(7)), (vec![TOP, 3, OWN, 7, inner], Some(OWN)));
        assert!(group.is_outermost(inner) && !group.is_outermost(7));
    }

    #[test]
    fn nothing_is_in_itself() {
        let group = Group::of_far(7, TEN, Bell::default(), |_, _| true);
        group.reflect(vec![spot(TOP, TOP, None), spot(3, 4, None), spot(4, 3, None), spot(5, 5, None), spot(7, TOP, None), spot(6, 7, None)]);
        assert_eq!(ids(&group, 7, &[3, 4, 5, 6]), [TOP, 7]);
    }

    #[test]
    fn a_page_knows_what_is_in_a_far_frame() {
        let group = Group::default();
        let me = group.add(TOP, "");
        group.arrange(TOP, 0, vec![me]);
        group.put_into(me, 0, vec![spot(OWN + 1, me, Some(Some("https://b.test"))), spot(OWN + 2, OWN + 1, None)]);
        assert_eq!((ids(&group, TOP, &[OWN + 2]), group.own().len()), (vec![TOP, me, OWN + 1, OWN + 2], 2));
        assert!(group.post(OWN + 2, letter("deep")) && group.is_writing());
        let passing = group.take_passing(me);
        assert!(passing.len() == 1 && passing[0].0 == OWN + 2 && !group.is_writing());
        // Not from a stand-in that is gone.
        group.put_into(me, 5, Vec::new());
        assert_eq!(ids(&group, TOP, &[me]).len(), 3);
        group.put_into(me, 0, Vec::new());
        assert_eq!(ids(&group, TOP, &[me]), [TOP, me]);
    }
}
