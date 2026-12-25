//! The documents around a frame whose page is in another process, see
//! `lean_ipc::far_frame`. The group of such a frame has them as members without a
//! mailbox, with the numbers that they have on their page; what is written to them
//! goes to the browser. Members of this process have numbers from [`OWN`] on.

use super::*;

/// No page gets so far with the numbers of its own frames.
const OWN: u32 = 1 << 30;

/// Who is not here.
pub(super) struct Mirror {
    /// The frame that is here.
    me: u32,
    /// Takes a letter to somebody else. Returns whether there was room.
    post: Box<dyn Fn(u32, Letter) -> bool + Send + Sync>,
}

impl Mirror {
    /// Whether a member is in this process.
    fn has(&self, id: u32) -> bool {
        id == self.me || id >= OWN
    }

    /// Passes a letter on that is for somebody else, else returns it.
    pub fn pass(&self, to: u32, letter: Letter) -> Result<bool, Letter> {
        if self.has(to) { Err(letter) } else { Ok((self.post)(to, letter)) }
    }
}

impl Group {
    /// The group of the frame `me` of a page in another process. `bell` rings when
    /// that page has something to do about the frame.
    pub fn of_far(me: u32, bell: Bell, post: impl Fn(u32, Letter) -> bool + Send + Sync + 'static) -> Group {
        let group = Group::default();
        {
            let mut tree = group.lock();
            tree.last = OWN;
            tree.members.insert(me, Member { around: Some(TOP), ..Member::default() });
            if let Some(top) = tree.members.get_mut(&TOP) {
                top.children = vec![me];
                top.bell = bell;
            }
        }
        let _ = group.mirror.set(Mirror { me, post: Box::new(post) });
        group
    }

    /// The page and its frames, in order, are these now.
    pub fn reflect(&self, all: Vec<Spot>) {
        let Some(mirror) = self.mirror.get() else { return };
        let mut tree = self.lock();
        let mut children = Vec::new();
        for spot in all.into_iter().filter(|s| s.id < OWN) {
            if spot.id != TOP {
                children.push(spot.id);
            }
            let member = tree.members.entry(spot.id).or_insert_with(|| Member { around: Some(TOP), ..Member::default() });
            member.name = spot.name;
            // What this process shows itself it knows better.
            if spot.id != mirror.me {
                member.entered = spot.origin.is_some();
                member.origin = spot.origin.flatten();
            }
        }
        // Until the page itself is told of its end, the frame stays.
        if !children.contains(&mirror.me) {
            children.push(mirror.me);
        }
        tree.members.retain(|id, _| *id == TOP || mirror.has(*id) || children.contains(id));
        if let Some(top) = tree.members.get_mut(&TOP) {
            top.children = children;
        }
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

    /// The page and its frames, for one of them: see [`reflect`](Self::reflect).
    pub fn around_far(&self) -> (u64, Vec<Spot>) {
        let (version, all) = self.sight(TOP, &BTreeSet::new());
        (version, all.into_iter().filter(|s| s.id == TOP || s.around == Some(TOP)).collect())
    }

    /// How many frames a document has.
    pub fn count(&self, id: u32) -> usize {
        self.lock().members.get(&id).map_or(0, |m| m.children.len())
    }

    /// A far frame has so many frames: empty ones take their places here. `document`
    /// is the number of its stand-in, `places` what there was before.
    pub fn set_inner(&self, id: u32, document: u64, places: &mut Vec<u32>, count: usize) {
        while places.len() > count {
            if let Some(last) = places.pop() {
                self.remove(last);
            }
        }
        while places.len() < count {
            places.push(self.add_to(id, document, ""));
        }
        self.arrange(id, document, places.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spot(id: u32, origin: Option<Option<&str>>) -> Spot {
        Spot { id, around: None, name: format!("n{id}"), origin: origin.map(|o| o.map(str::to_owned)) }
    }

    #[test]
    fn who_is_elsewhere_is_seen_and_written_to() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let to = sent.clone();
        let group = Group::of_far(7, Bell::default(), move |id, letter: Letter| {
            to.lock().unwrap().push((id, letter.text));
            true
        });
        group.reflect(vec![spot(TOP, Some(Some("https://a.test"))), spot(3, Some(None)), spot(7, None), spot(OWN + 1, None)]);
        let ids = |g: &Group| g.sight(7, &BTreeSet::new()).1.iter().map(|s| s.id).collect::<Vec<_>>();
        assert_eq!(ids(&group), [TOP, 3, 7]);
        assert_eq!((group.origin(TOP), group.origin(3)), (Some(Some("https://a.test".into())), Some(None)));
        assert_eq!((group.around(7), group.name(7).as_str()), (Some(TOP), "n7"));
        let letter = |text: &str| Letter { from: 7, origin: String::new(), target: "*".into(), port: None, text: text.into() };
        assert!(group.post(TOP, letter("up")) && group.post(3, letter("aside")));
        assert_eq!(*sent.lock().unwrap(), [(TOP, "up".to_owned()), (3, "aside".to_owned())]);
        assert!(!group.is_writing());
        // A frame in it is here.
        let inner = group.add(7, "");
        assert!(inner > OWN && group.post(inner, letter("in")) && sent.lock().unwrap().len() == 2);
        group.reflect(vec![spot(TOP, Some(None))]);
        assert_eq!(ids(&group), [TOP, 7]);
    }

    #[test]
    fn a_far_frame_has_as_many_frames_as_it_says() {
        let group = Group::default();
        let me = group.add(TOP, "");
        let mut places = Vec::new();
        for count in [3, 1, 2, 0] {
            group.set_inner(me, 0, &mut places, count);
            assert_eq!((group.count(me), places.len()), (count, count));
        }
    }
}
