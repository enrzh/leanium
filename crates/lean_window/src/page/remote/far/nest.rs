//! Far frames in far frames. The process of such a frame has the stand-ins for those
//! in it, and says of them what the page says of its own; it counts as little. What is
//! in what the browser puts together itself:
//!
//! * in which frame another one is follows from the document that has asked for it, and
//!   never changes: the browser knows for which frame it gave that out;
//! * each open frame has a block of numbers for the documents in it, and a stand-in in
//!   the frame has to have a number of that;
//! * where a frame is on the page follows from the places of all that are around it.
//!   What its process says is cut off it can only cut off more;
//! * input reaches a frame only out of what the frame around it was sent, see `input`.
//!
//! What is around a frame here is the next far frame, or the page. There may be frames in
//! between that are of the same site as that one, so in its process: it knows how these are
//! scrolled, and says where in all of them the frame is. Which of them it is in, script
//! hears from the same process, so that only counts for what is of its site anyway.

use std::ops::Range;

use lean_ipc::far_frame::{block, overlap, Letter, EVERY_FRAME, MAX_SPOTS};
use lean_ipc::turn::{around, back, led, Turn};

use super::*;

/// Most bytes of the names of all documents that one process tells of a frame, or of
/// the page. All of them go to every other process.
const MAX_NAMES: usize = 32 << 10;
/// Most pixels of the picture of a frame that is more than one for one: the pictures of all
/// frames of a page fit in what they may have.
const MAX_DETAILED: f32 = 2_000_000.0;

/// Of the numbers of documents, those of the page and its own frames.
fn of_page() -> Range<u32> {
    1..block(0).map_or(1, |b| b.start)
}

/// How many pixels the pictures of a frame have for one of the screen, along each side. Only
/// a few steps, as each is a new picture, which a frame that grows bit by bit would need all
/// the time.
fn detail(turn: Option<Turn>, size: Window) -> f32 {
    let Some(turn) = turn else { return 1.0 };
    let fits = |times: &f32| size.width * size.height * (size.scale * times).powi(2) <= MAX_DETAILED;
    let wanted = [0.25, 0.5, 1.0, 2.0, 4.0].into_iter().find(|times| turn.grows() <= times * 1.05).unwrap_or(4.0);
    let mut times = wanted;
    while times > 1.0 && !fits(&times) {
        times /= 2.0;
    }
    times
}

/// Where a frame is on the page, with its own size, how it is scaled and turned around its
/// top left corner, and the box around the part of it which is seen.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Whole {
    pub area: [f32; 4],
    pub turn: Option<Turn>,
    pub clip: [f32; 4],
}

impl Whole {
    /// Something in the page itself.
    pub fn of(place: Place) -> Whole {
        Whole { area: place.area, turn: place.turn, clip: overlap(around(place.turn, place.area), place.clip) }
    }

    /// Something in the frame.
    pub fn inner(&self, place: Place) -> Whole {
        let outer = Place { frame: 0, area: self.area, turn: self.turn, clip: self.clip, fixed: false };
        Whole::of(place.within(&outer))
    }

    /// The box on the page around all of it, also what is cut off: it says how far away the
    /// frame is, which nothing of `clip` does if none of it is seen.
    pub fn bounds(&self) -> [f32; 4] {
        around(self.turn, self.area)
    }

    /// The box on the page around something in the frame.
    pub fn part(&self, [x, y, width, height]: [f32; 4]) -> [f32; 4] {
        let (x, y) = led(self.turn, (x, y));
        around(self.turn, [self.area[0] + x, self.area[1] + y, width, height])
    }

    /// Where a point of the page is in the frame, and whether it is seen there.
    pub fn place(&self, (x, y): (f32, f32)) -> ((f32, f32), bool) {
        let [left, top, width, height] = self.clip;
        let inside = x >= left && y >= top && x < left + width && y < top + height;
        let (x, y) = (x - self.area[0], y - self.area[1]);
        if self.turn.is_none() {
            return ((x, y), inside);
        }
        // The box around it is not all of it.
        let Some([a, b, c, d]) = back(self.turn) else { return ((0.0, 0.0), false) };
        let (x, y) = (a * x + c * y, b * x + d * y);
        ((x, y), inside && x >= 0.0 && y >= 0.0 && x < self.area[2] && y < self.area[3])
    }

    /// Where a control of the frame is on the page, as far as the frame is seen there: of
    /// one beyond that the edge that is nearest. The list that the window opens at it may
    /// go beyond the frame, as in one process. `None` if nothing of the frame is seen.
    pub fn keep(&self, control: [f32; 4]) -> Option<[f32; 4]> {
        let [_, _, width, height] = self.clip;
        if !(width > 0.0 && height > 0.0) {
            return None;
        }
        let control = self.part(control);
        let along = |i: usize| {
            let (least, most) = (self.clip[i], self.clip[i] + self.clip[i + 2]);
            // Whatever the process says, the edges are numbers and in order.
            let held = |at: f32| at.max(least).min(most);
            let (from, to) = (held(control[i]), held(control[i] + control[i + 2]));
            (from, (to - from).max(0.0))
        };
        let ((left, width), (top, height)) = (along(0), along(1));
        Some([left, top, width, height])
    }
}

/// Those of `all` that have a number of `own` and are in `root`, or in one before them.
/// Names for which there is no room are lost.
fn sound(all: Vec<Near>, root: u32, own: Range<u32>) -> Vec<Near> {
    let mut seen = BTreeSet::from([root]);
    let mut has = |near: &Near| own.contains(&near.id) && near.around.is_some_and(|a| seen.contains(&a)) && seen.insert(near.id);
    let mut room = MAX_NAMES;
    let named = |mut near: Near| {
        match room.checked_sub(near.name.len()) {
            Some(left) => room = left,
            None => near.name = String::new(),
        }
        near
    };
    all.into_iter().filter(|near| has(near)).map(named).collect()
}

impl Far {
    /// The process that has the stand-in of a frame: that of the page, or of a site.
    fn holder(&self, holder: Option<u32>) -> Option<(&Arc<Documents>, &Port)> {
        match holder {
            None => Some((&self.home, &self.page)),
            Some(_) => self.site(holder).and_then(|s| Some((&s.documents, s.port.as_ref()?))),
        }
    }

    pub(super) fn holder_of(&self, number: u32) -> Option<(Arc<Documents>, Port)> {
        self.holder(self.frames.get(&number)?.holder).map(|(documents, port)| (documents.clone(), port.clone()))
    }

    /// To the process with the stand-in of a frame. If it does not read, its
    /// connection ends.
    pub(super) fn say_up(&self, number: u32, word: Word) {
        if let Some(frame) = self.frames.get(&number) {
            self.say_holder(frame.holder, number, word);
        }
    }

    pub(super) fn say_holder(&self, holder: Option<u32>, number: u32, word: Word) {
        if let Some((_, port)) = self.holder(holder) {
            let message: FromBrowser<Down> = Sent::Own(Down::Far(word));
            // A letter for which there is no room is lost.
            let _ = port.send(number.into(), &message);
        }
    }

    /// There is a stand-in with the number `me`. Returns whether that can be.
    pub(super) fn claim(&mut self, holder: Option<u32>, number: u32, me: u32) -> bool {
        let Some(frame) = self.frames.get(&number).filter(|f| f.holder == holder && f.me.is_none()) else { return false };
        // Where it is does not follow from that number, but the number from where it is.
        let own = match frame.parent {
            None => Some(of_page()),
            Some(parent) => self.frames.get(&parent).filter(|p| p.open).and_then(|p| block(p.room)),
        };
        if own.is_none_or(|own| !own.contains(&me)) || self.frames.values().any(|f| f.me == Some(me)) {
            return false;
        }
        if let Some(frame) = self.frames.get_mut(&number) {
            frame.me = Some(me);
        }
        true
    }

    /// Whether a frame is `outer`, or somewhere in that.
    pub(super) fn is_within(&self, number: u32, outer: u32) -> bool {
        let mut at = Some(number);
        while let Some(n) = at {
            if n == outer {
                return true;
            }
            // One that is in another came after that, so this ends.
            at = self.frames.get(&n).and_then(|f| f.parent);
        }
        false
    }

    /// Where a frame is on the page as that is scrolled now, if that is known.
    pub(super) fn whole(&self, number: u32) -> Option<Whole> {
        self.whole_at(number, self.scroll)
    }

    /// The same for another scroll position. With that of the top, what does not scroll is
    /// where the window has it.
    pub(super) fn whole_at(&self, number: u32, scroll: (f32, f32)) -> Option<Whole> {
        let frame = self.frames.get(&number)?;
        let place = frame.place?;
        Some(match frame.parent {
            Some(parent) => self.whole_at(parent, scroll)?.inner(place),
            None if place.fixed => {
                let moved = |[x, y, width, height]: [f32; 4]| [x + scroll.0, y + scroll.1, width, height];
                Whole::of(Place { area: moved(place.area), clip: moved(place.clip), ..place })
            }
            None => Whole::of(place),
        })
    }

    /// Whether the page does not scroll it, itself or with what is around it.
    pub(super) fn is_fixed(&self, number: u32) -> bool {
        let Some(frame) = self.frames.get(&number) else { return false };
        match frame.parent {
            Some(parent) => self.is_fixed(parent),
            None => frame.place.is_some_and(|p| p.fixed),
        }
    }

    /// The page is scrolled. What is drawn over frames that stay goes along with them.
    pub(super) fn scrolled(&mut self, to: (f32, f32)) {
        self.marked |= self.scroll != to && self.frames.values().any(|f| f.place.is_some_and(|p| p.fixed));
        self.scroll = to;
    }

    /// The page, or the frame `parent`, says where the far frames in it are.
    pub(super) fn places(&mut self, parent: Option<u32>, places: Vec<Place>) {
        let holder = parent.and_then(|p| self.frames.get(&p)).and_then(|f| f.site);
        let mut before = BTreeMap::new();
        for (number, frame) in self.frames.iter_mut().filter(|(_, f)| f.holder == holder && f.parent == parent) {
            before.insert(*number, frame.place.take());
        }
        for place in places {
            let number = place.frame;
            let own = |f: &&mut Frame| f.holder == holder && f.parent == parent;
            if let Some(frame) = self.frames.get_mut(&number).filter(own) {
                frame.place = Some(place);
                // The layout may have been shown before this was heard.
                if before.insert(number, None) != Some(Some(place)) {
                    self.changed.insert(number);
                }
            }
        }
        self.marked = true;
        // They move with it.
        let inner: Vec<u32> = self.frames.iter().filter(|(_, f)| f.depth > 1).map(|(n, _)| *n).collect();
        self.changed.extend(inner);
        self.look_closer();
    }

    /// Has frames that are scaled on the page make pictures for that.
    pub(super) fn look_closer(&mut self) {
        let numbers: Vec<u32> = self.frames.keys().copied().collect();
        for number in numbers {
            let turn = self.whole_at(number, (0.0, 0.0)).and_then(|w| w.turn);
            let Some(frame) = self.frames.get_mut(&number) else { continue };
            let detail = frame.size.map_or(1.0, |size| detail(turn, size));
            let transformed = turn.is_some();
            if (frame.detail, frame.transformed) != (detail, transformed) {
                (frame.detail, frame.transformed) = (detail, transformed);
                self.say_to(number, Word::Detail(detail, transformed));
            }
        }
    }

    /// Ends what the process of a frame shows for it, with all that is in that.
    pub(super) fn close(&mut self, number: u32) {
        self.end_screen(Some(number), true);
        self.unseek(number);
        let Some(frame) = self.frames.get(&number) else { return };
        if let Some(me) = frame.me.filter(|_| frame.open) {
            // Extensions may be in it.
            self.out.push(Update::ExtensionIn(Box::new(FrameSaid { frame: me, gone: true, ..FrameSaid::default() })));
        }
        self.say(frame, Word::Close);
        if let Some(site) = self.site(frame.site).filter(|_| frame.open) {
            site.documents.unembed(frame.room);
        }
        let inner: Vec<u32> = self.frames.iter().filter(|(_, f)| f.parent == Some(number)).map(|(n, _)| *n).collect();
        for inner in inner {
            self.leave(inner, Some(number));
            self.close(inner);
            self.quit(inner);
            self.frames.remove(&inner);
        }
        if let Some(frame) = self.frames.get_mut(&number) {
            // Its server need not go on.
            (frame.open, frame.stream) = (false, None);
            frame.printing = print::Printing::default();
            frame.inner.clear();
            frame.marks = Overlay::default();
            frame.recent.clear();
            frame.downs.clear();
            frame.wheels.clear();
            frame.gesture = None;
        }
        self.moved = true;
        self.marked = true;
    }

    // ----- who is where -----

    /// The page says which documents it has.
    pub(super) fn page_has(&mut self, spots: Vec<Near>) {
        let top = spots.iter().find(|n| n.id == TOP).cloned().unwrap_or_default();
        let mut all = vec![Near { around: None, ..top }];
        all.extend(sound(spots, TOP, of_page()));
        self.spots = Some(all);
        self.moved = true;
    }

    /// The process of a frame says which are in that.
    pub(super) fn frame_has(&mut self, number: u32, spots: Vec<Near>) {
        if let Some(frame) = self.frames.get_mut(&number) {
            if let (Some(me), Some(own)) = (frame.me, block(frame.room)) {
                frame.inner = sound(spots, me, own);
                self.moved = true;
            }
        }
    }

    /// Adds what is in `root` as its process tells, and what is in the far frames there.
    /// Each comes after the one that it is in, with an origin that is sure.
    fn grow(&self, spots: &[Near], root: u32, documents: &Documents, out: &mut Vec<Near>) {
        let far = |id: u32| self.frames.iter().find(|(_, f)| f.me == Some(id));
        for near in spots {
            // What is in a far frame is not for the one around that to say.
            if out.len() >= MAX_SPOTS || near.around.is_some_and(|a| a != root && far(a).is_some()) {
                continue;
            }
            let known = |origin: String| Some(Some(origin).filter(|o| !o.is_empty() && o != "null"));
            let far = far(near.id);
            let origin = match far {
                _ if near.id == TOP => known(self.home.first().origin()),
                Some((_, frame)) => known(frame.origin.clone()),
                None => near.origin.as_ref().map(|origin| origin.as_deref().and_then(|o| documents.origin_of_home(o))),
            };
            out.push(Near { origin, ..near.clone() });
            if let Some((number, _)) = far {
                self.grow_in(*number, out);
            }
        }
    }

    fn grow_in(&self, number: u32, out: &mut Vec<Near>) {
        let Some(frame) = self.frames.get(&number).filter(|f| f.open) else { return };
        if let (Some(me), Some(site)) = (frame.me, self.site(frame.site)) {
            self.grow(&frame.inner, me, &site.documents, out);
        }
    }

    /// All documents of the page.
    pub(super) fn around(&self) -> Vec<Near> {
        let mut out = Vec::new();
        self.grow(self.spots.as_deref().unwrap_or_default(), TOP, &self.home, &mut out);
        out
    }

    /// Tells a process which documents there are, once for all of its frames. If it has
    /// not read what it was told before, it hears only this.
    pub(super) fn tell_site(&mut self, number: Option<u32>, around: &[Near]) {
        let Some(site) = self.sites.iter_mut().find(|s| Some(s.number) == number && s.told != around) else { return };
        if let Some(port) = &site.port {
            site.told = around.to_vec();
            let message: FromBrowser<Down> = Sent::Own(Down::Far(Word::Around(around.to_vec())));
            let _ = port.send_latest(EVERY_FRAME.into(), &message);
        }
    }

    pub(super) fn tell_around(&mut self) {
        let around = self.around();
        // The others hear of it with their first frame.
        let open: BTreeSet<u32> = self.frames.values().filter(|f| f.open).filter_map(|f| f.site).collect();
        open.into_iter().for_each(|site| self.tell_site(Some(site), &around));
        let numbers: Vec<u32> = self.frames.keys().copied().collect();
        for number in numbers {
            let mut inner = Vec::new();
            self.grow_in(number, &mut inner);
            let Some(frame) = self.frames.get_mut(&number) else { continue };
            // The process of a far frame hears of all with that.
            let above = frame.holder.is_none() && frame.me.is_some() && frame.told_inner != inner;
            if above {
                frame.told_inner = inner.clone();
                let message: FromBrowser<Down> = Sent::Own(Down::Far(Word::Around(inner)));
                let _ = self.page.send_latest(number.into(), &message);
            }
        }
    }

    // ----- letters -----

    /// The documents that write from the process of the page, or of a far frame.
    /// `from` is the frame whose document says that it writes, or in which one does;
    /// none is the page.
    pub(super) fn write(&mut self, from: Option<u32>, letter: Letter) {
        // Else the reader may not know the writer yet. This goes in the faster lane.
        if std::mem::take(&mut self.moved) {
            self.tell_around();
        }
        let is_far = self.frames.values().any(|f| f.me == Some(letter.from));
        // Under all sandboxes of the frame that it says it is in.
        let (by, writer) = match from.map(|n| self.frames.get(&n)) {
            // Far frames write for themselves.
            None if is_far || !of_page().contains(&letter.from) && letter.from != TOP => return,
            None => (self.home.get(letter.by), letter.from),
            Some(None) => return,
            Some(Some(frame)) => {
                let (Some(site), Some(me)) = (self.site(frame.site), frame.me) else { return };
                let is_in = !is_far && frame.inner.iter().any(|n| n.id == letter.from);
                (site.documents.get_in(frame.room, letter.by), if is_in { letter.from } else { me })
            }
        };
        let origin = by.map_or_else(|| "null".into(), |by| by.origin());
        let letter = Letter { from: writer, origin, ..letter };
        let any = letter.target == "*";
        let is_for = |f: &Frame| f.me == Some(letter.to) || f.inner.iter().any(|n| n.id == letter.to);
        let to = self.frames.iter().find(|(_, f)| is_for(f)).map(|(n, _)| *n);
        for number in from.into_iter().chain(to) {
            if let Some(frame) = self.frames.get_mut(&number) {
                frame.wrote = true;
            }
        }
        if let Some(to) = self.frames.values().find(|f| f.me == Some(letter.to)) {
            // An origin like no other is "" here, and nobody can name it.
            if any || (!to.origin.is_empty() && letter.target == to.origin) {
                self.say(to, Word::Letter(Box::new(letter)));
            }
        } else if let Some(to) = self.frames.values().find(|f| f.inner.iter().any(|n| n.id == letter.to)) {
            // The process knows the origin of each; the site is what counts here.
            if self.site(to.site).is_some_and(|s| s.documents.may_read(false, &letter.target)) {
                self.say(to, Word::Letter(Box::new(letter)));
            }
        } else if let Some(from) = from.filter(|_| self.home.may_read(letter.to == TOP, &letter.target)) {
            // By the stand-in in the page that is around the writer.
            let mut stand = from;
            while let Some(parent) = self.frames.get(&stand).and_then(|f| f.parent) {
                stand = parent;
            }
            self.say_up(stand, Word::Letter(Box::new(letter)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(id: u32, around: u32) -> Near {
        Near { id, around: Some(around), ..Near::default() }
    }

    #[test]
    fn a_process_speaks_only_for_what_is_in_its_frame() {
        let own = block(3).unwrap();
        let (a, b) = (own.start, own.start + 1);
        let ids = |all: Vec<Near>| sound(all, 5, own.clone()).iter().map(|n| n.id).collect::<Vec<_>>();
        assert_eq!(ids(vec![near(a, 5), near(b, a)]), [a, b]);
        // In each other, in itself, twice, elsewhere, or of another frame.
        assert_eq!(ids(vec![near(a, b), near(b, a), near(a, a)]), [0; 0]);
        assert_eq!(ids(vec![near(a, 5), near(a, 5), near(b, 0), near(own.end, 5), near(5, a)]), [a]);
        assert!(!of_page().contains(&TOP) && of_page().contains(&1) && !of_page().contains(&own.start));
    }

    /// What one process tells is told to all others.
    #[test]
    fn names_have_so_much_room_together() {
        let own = block(3).unwrap();
        let named = |i: u32, length: usize| Near { name: "n".repeat(length), ..near(own.start + i, 5) };
        let all: Vec<Near> = (0..200).map(|i| named(i, 1024)).chain([named(200, 0)]).collect();
        let told = sound(all, 5, own.clone());
        assert_eq!(told.len(), 201);
        assert_eq!(told.iter().map(|n| n.name.len()).sum::<usize>(), MAX_NAMES);
        // Those that are usual stay.
        let all: Vec<Near> = (0..256).map(|i| named(i, 100)).collect();
        assert!(sound(all, 5, own.clone()).iter().all(|n| n.name.len() == 100));
    }

    #[test]
    fn a_list_opens_at_its_frame() {
        let seen = Whole { area: [100.0, 50.0, 200.0, 100.0], turn: None, clip: [100.0, 50.0, 200.0, 80.0] };
        assert_eq!(seen.keep([10.0, 20.0, 60.0, 20.0]), Some([110.0, 70.0, 60.0, 20.0]));
        // Partly beyond the edge: the list opens right there.
        assert_eq!(seen.keep([10.0, 70.0, 60.0, 20.0]), Some([110.0, 120.0, 60.0, 10.0]));
        // One that is scrolled away, and one that somebody wants over the page.
        assert_eq!(seen.keep([10.0, 500.0, 60.0, 20.0]), Some([110.0, 130.0, 60.0, 0.0]));
        assert_eq!(seen.keep([-80.0, -50.0, 5000.0, 20.0]), Some([100.0, 50.0, 200.0, 0.0]));
        for wild in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1e8, -1e8, f32::MAX] {
            let [left, top, width, height] = seen.keep([wild; 4]).unwrap();
            assert!(left >= 100.0 && top >= 50.0 && left + width <= 300.0 && top + height <= 130.0, "{wild}");
        }
        assert_eq!(Whole { clip: [100.0, 50.0, 0.0, 80.0], ..seen }.keep([10.0, 20.0, 60.0, 20.0]), None);
    }

    #[test]
    fn a_frame_is_seen_where_all_around_it_are() {
        let outer = Whole { area: [100.0, 50.0, 200.0, 100.0], turn: None, clip: [100.0, 50.0, 200.0, 100.0] };
        let inner = outer.inner(Place::new(1, [150.0, -20.0, 100.0, 60.0]));
        assert_eq!(inner, Whole { area: [250.0, 30.0, 100.0, 60.0], turn: None, clip: [250.0, 50.0, 50.0, 40.0] });
        assert_eq!(inner.place((260.0, 60.0)), ((10.0, 30.0), true));
        assert_eq!((inner.place((260.0, 40.0)).1, inner.place((310.0, 60.0)).1), (false, false));
        let hidden = outer.inner(Place::new(1, [0.0, 500.0, 10.0, 10.0]));
        assert!(hidden.clip[3] == 0.0 && !hidden.place((105.0, 555.0)).1);
        assert_eq!(hidden.bounds(), hidden.area);
        // A frame in between cuts off more, but nothing brings back what is cut off.
        let cut = |clip| outer.inner(Place { clip, ..Place::new(1, [10.0, 10.0, 50.0, 50.0]) }).clip;
        assert_eq!(cut([10.0, 10.0, 20.0, 5.0]), [110.0, 60.0, 20.0, 5.0]);
        assert_eq!(cut([-500.0, -500.0, 5000.0, 5000.0]), [110.0, 60.0, 50.0, 50.0]);
        assert_eq!(Whole::of(Place { clip: [5.0, -5.0, 90.0, 90.0], ..Place::new(1, [0.0, 0.0, 9.0, 9.0]) }).clip, [5.0, 0.0, 4.0, 9.0]);
    }

    #[test]
    fn a_turned_frame_is_hit_where_it_is_seen() {
        // A quarter to the right, and twice as large: it goes down and to the left.
        let turn = Turn::new([0.0, 2.0, -2.0, 0.0]);
        let outer = Whole::of(Place::turned(1, [300.0, 50.0, 100.0, 60.0], turn));
        assert_eq!((outer.clip, outer.bounds()), ([180.0, 50.0, 120.0, 200.0], outer.clip));
        assert_eq!(outer.place((280.0, 70.0)), ((10.0, 10.0), true));
        assert!(!outer.place((310.0, 70.0)).1);
        let inner = outer.inner(Place::new(2, [20.0, 10.0, 30.0, 30.0]));
        assert_eq!((inner.area, inner.turn, inner.clip), ([280.0, 90.0, 30.0, 30.0], turn, [220.0, 90.0, 60.0, 60.0]));
        assert_eq!(outer.keep([20.0, 10.0, 30.0, 30.0]), Some([220.0, 90.0, 60.0, 60.0]));
        // Askew the box around it is larger than it.
        let askew = Whole::of(Place::turned(1, [100.0, 100.0, 100.0, 100.0], Turn::new([0.7, 0.7, -0.7, 0.7])));
        assert!(askew.place((100.0, 150.0)).1 && !askew.place((40.0, 105.0)).1);
        // On its edge there is nothing to hit.
        assert!(!Whole::of(Place::turned(1, [0.0, 0.0, 9.0, 9.0], Turn::new([0.0, 0.0, 0.0, 1.0]))).place((0.0, 1.0)).1);
    }

    #[test]
    fn a_large_frame_has_a_picture_for_that() {
        let size = Window { width: 300.0, height: 200.0, scale: 2.0 };
        let of = |by: f32, size: Window| detail(Turn::new([by, 0.0, 0.0, by]), size);
        assert_eq!([0.1, 0.4, 0.9, 1.3, 2.0, 9.0].map(|by| of(by, size)), [0.25, 0.5, 1.0, 2.0, 2.0, 2.0]);
        assert_eq!(detail(None, size), 1.0);
        // Not if that is too much, and never less than it is by itself.
        assert_eq!(of(3.0, Window { width: 3000.0, height: 2000.0, scale: 2.0 }), 1.0);
    }
}
