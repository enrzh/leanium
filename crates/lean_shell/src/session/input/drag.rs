//! Drag and drop: `draggable`, links, pictures and selected text, and what is dropped here,
//! files of the user too.
//!
//! The browser owns a drag, see [`lean_ipc::drag`]: a page says that one begins
//! ([`Update::Drag`]), and hears from then on only of what is over it or dropped on it
//! ([`Command::Drag`]). It gets the data of a drag with the drop, also of one that has begun in
//! itself: script has to do without it before, and so does all of this.
//!
//! SEAM: text that is dropped elsewhere than in its own field is copied, never moved. Nothing
//! scrolls while something is dragged to the edge.

use lean_ipc::drag::{self, effects, effects_name, Drag, Start, Step, COPY, LINK, MOVE};
use lean_js::ChosenFile;

use super::*;

/// So far the pointer goes before a press becomes a drag, in CSS px.
const FAR: f32 = 4.0;
/// Letters of what is dragged that the user sees.
const MOST_LETTERS: usize = 80;

const PLAIN: &str = "text/plain";
const HTML: &str = "text/html";
const URLS: &str = "text/uri-list";

/// What a press can become the drag of.
enum What {
    /// The element says `draggable=true`.
    Element,
    Link,
    Picture,
    /// Selected text, and the field or the host that it can be edited in.
    Text(Option<NodeId>),
}

struct Begun {
    node: NodeId,
    what: What,
    point: (f32, f32),
}

/// What is dragged from here or over this document.
#[derive(Default)]
pub(in crate::session) struct Drags {
    begun: Option<Begun>,
    /// Where the drag began that goes on.
    source: Option<NodeId>,
    /// The field or the host that its text is of.
    text_in: Option<NodeId>,
    /// The frame that it began in.
    frame: Option<NodeId>,
    /// What it is over, which may be a frame.
    over: Option<NodeId>,
    /// What would be done with it there, in one bit.
    effect: u8,
    /// Script takes it. Else it is the browser that does.
    by_script: bool,
}

impl Drags {
    /// One has begun in a frame.
    pub(in crate::session) fn from_frame(node: NodeId) -> Drags {
        Drags { frame: Some(node), ..Drags::default() }
    }
}

/// The first words of a text.
fn excerpt(text: &str) -> String {
    let words: Vec<&str> = text.split_whitespace().take(MOST_LETTERS).collect();
    words.join(" ").chars().take(MOST_LETTERS).collect()
}

fn quoted(text: &str) -> String {
    text.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;")
}

/// What a text field takes of it.
fn words_of(items: &[(String, String)]) -> Option<String> {
    let of = |kind: &str| items.iter().find(|i| i.0 == kind).map(|i| i.1.as_str());
    let first = |list: &str| list.lines().find(|l| !l.starts_with('#')).unwrap_or_default().to_owned();
    of(PLAIN).map(str::to_owned).or_else(|| of(URLS).map(first))
}

/// What is done if script does not say it.
fn usual(allowed: u8, mods: Mods) -> u8 {
    let wanted = [mods.alt.then_some(COPY), mods.ctrl.then_some(LINK), Some(COPY), Some(LINK), Some(MOVE)];
    wanted.into_iter().flatten().find(|e| e & allowed != 0).unwrap_or(0)
}

impl PageSession<'_> {
    // ----- where a drag begins -----

    /// The button went down here. Notes what a movement would drag, before the press changes
    /// what is selected. Returns whether the press is for selected text, which stays then.
    pub(super) fn note_drag(&mut self, hit: HitResult, point: (f32, f32), mods: Mods) -> bool {
        self.input.drags.begun = None;
        if self.input.clicks > 1 || mods.shift || mods.primary() {
            return false;
        }
        let target = hit.node;
        if !self.engine.doc(|d| connected(d, target)) {
            return false;
        }
        if let Some(within) = self.on_chosen_text(point) {
            self.input.drags.begun = Some(Begun { node: target, what: What::Text(within), point });
            return true;
        }
        // The pages of a file are pictures, but what is on them is selected.
        if self.is_sheet(target) {
            return false;
        }
        let edits = self.host_of(target).is_some();
        let found = self.engine.doc(|d| {
            for n in std::iter::once(target).chain(around(d, target)) {
                if !d.is_html_element(n) {
                    continue;
                }
                match d.attr_by_name(n, "draggable") {
                    Some(v) if v.eq_ignore_ascii_case("true") => return Some((n, What::Element)),
                    Some(v) if v.eq_ignore_ascii_case("false") => continue,
                    _ => {}
                }
                match d.tag(n) {
                    // A control is there to be pressed.
                    Some(a::BUTTON | a::INPUT | a::SELECT | a::TEXTAREA) => return None,
                    Some(a::A) if !edits && d.attr(n, a::HREF).is_some() => return Some((n, What::Link)),
                    // One in a link goes with that.
                    Some(a::IMG) if !edits && link_of(d, n).is_none() => return Some((n, What::Picture)),
                    _ => {}
                }
            }
            None
        });
        self.input.drags.begun = found.map(|(node, what)| Begun { node, what, point });
        false
    }

    /// Whether a movement would drag something, so that nothing is selected with it.
    pub(super) fn may_drag(&self) -> bool {
        self.input.drags.begun.is_some()
    }

    /// Whether the point is on selected text, and what that can be edited in. The text of a
    /// password stays where it is.
    fn on_chosen_text(&mut self, point: (f32, f32)) -> Option<Option<NodeId>> {
        let marks = self.marks();
        // What is selected on the page counts before what is in a field.
        let on_page = self.selection().is_some() || self.has_chosen();
        let edit = self.input.edit.as_ref().filter(|_| !on_page).map(|e| (e.node, e.kind));
        if edit.is_some_and(|e| e.1 == TextKind::Password) {
            return None;
        }
        let scroll = if marks.fixed { (0.0, 0.0) } else { self.view.borrow().scroll };
        let (x, y) = (point.0 + scroll.0, point.1 + scroll.1);
        let on = if on_page { self.selection_marks() } else { marks.selection };
        let on = on.iter().any(|r| x >= r.x && x < r.right() && y >= r.y && y < r.bottom());
        on.then(|| edit.map(|e| e.0).or_else(|| self.host_now().map(|h| h.node)))
    }

    /// The button came up again where it went down on selected text: that ends the selection,
    /// as a press elsewhere does at once.
    pub(super) fn end_press(&mut self) {
        let Some(Begun { node, what: What::Text(within), point }) = self.input.drags.begun.take() else { return };
        if self.input.edit.as_ref().is_some_and(|e| Some(e.node) == within) {
            return self.place_caret(point, false);
        }
        if within.is_some() {
            let at = self.hit(point).and_then(|h| h.text_offset);
            self.press_in_host(node, at, point, false);
            self.input.selecting_page = false;
        } else {
            self.choose_from(node, point, false, false);
            self.select_from(None, false);
        }
    }

    /// The pointer has moved. Returns whether a drag has begun with that.
    pub(super) fn begin_drag(&mut self, point: (f32, f32), mods: Mods) -> bool {
        let far = |b: &mut Begun| (b.point.0 - point.0).hypot(b.point.1 - point.1) >= FAR;
        if self.input.pressed.is_none_or(|p| p.1 != 0) {
            self.input.drags.begun = None;
        }
        let Some(begun) = self.input.drags.begun.take_if(far) else { return false };
        let node = begun.node;
        if !self.engine.doc(|d| d.is_alive(node) && connected(d, node)) {
            return false;
        }
        let load = self.load_of(&begun);
        // The event is about where the button went down.
        let here = std::mem::replace(&mut self.input.point, begun.point);
        let (prevented, load) = self.drag_event(node, "dragstart", load, TransferAccess::Write, None, mods);
        self.input.point = here;
        if prevented || !self.engine.doc(|d| d.is_alive(node) && connected(d, node)) {
            return false;
        }
        let mut items = load.items;
        drag::trim(&mut items);
        let shown = load.image.or_else(|| {
            let (r, fixed) = self.rect_of(node).filter(|_| !matches!(begun.what, What::Text(_) | What::Link))?;
            let scroll = if fixed { (0.0, 0.0) } else { self.view.borrow().scroll };
            Some((node, f64::from(begun.point.0 + scroll.0 - r.x), f64::from(begun.point.1 + scroll.1 - r.y)))
        });
        let image = shown.and_then(|(n, x, y)| {
            let (r, _) = self.rect_of(n)?;
            Some([x as f32, y as f32, r.width, r.height])
        });
        let label = match begun.what {
            What::Text(_) => words_of(&items).map(|t| excerpt(&t)),
            _ => Some(self.engine.doc(|d| excerpt(&d.text_content(node)))).filter(|t| !t.is_empty()),
        };
        let label = label.or_else(|| words_of(&items).map(|t| excerpt(&t))).unwrap_or_default();
        let drags = &mut self.input.drags;
        drags.source = Some(node);
        drags.text_in = if let What::Text(within) = begun.what { within } else { None };
        drags.frame = None;
        // The page hears of no pointer any more.
        (self.input.selecting, self.input.selecting_page, self.input.pull, self.input.pressed) = (false, false, None, None);
        let changes = self.engine.doc(|d| self.view.borrow_mut().states.set_active(d, None));
        self.restated(changes);
        self.tell_pointed(None);
        self.point(PointerAction::Cancel, Some(node), -1, mods);
        self.updates.push(Update::Drag(Box::new(Start { allowed: effects(&load.effect_allowed), items, label, image })));
        true
    }

    /// What is in a drag before script has a say.
    fn load_of(&mut self, begun: &Begun) -> Transfer {
        let mut items = Vec::new();
        let node = begun.node;
        if let What::Text(within) = begun.what {
            let edit = self.input.edit.as_ref().filter(|e| Some(e.node) == within).map(|e| e.text.selected().to_owned());
            let html = if edit.is_some() { String::new() } else { self.marked_html() };
            items.push((PLAIN.to_owned(), edit.or_else(|| self.selected_text()).unwrap_or_default()));
            if !html.is_empty() {
                items.push((HTML.to_owned(), html));
            }
            return Transfer { items, ..Transfer::default() };
        }
        let (link, picture) = self.engine.doc(|d| {
            let link = d.tag(node) == Some(a::A) && d.attr(node, a::HREF).is_some();
            (link, d.tag(node) == Some(a::IMG))
        });
        let url = if link { self.clicked(node).whole } else if picture { self.image_at(node) } else { None };
        // Code is of no use elsewhere, and would run as somebody else.
        if let Some(url) = url.filter(|u| u.scheme() != "javascript").map(String::from) {
            let html = if link {
                let text = self.engine.doc(|d| excerpt(&d.text_content(node)));
                format!("<a href=\"{}\">{}</a>", quoted(&url), quoted(&text))
            } else {
                format!("<img src=\"{}\">", quoted(&url))
            };
            items.extend([(URLS.to_owned(), url.clone()), (PLAIN.to_owned(), url), (HTML.to_owned(), html)]);
        }
        Transfer { items, ..Transfer::default() }
    }

    /// Fires an event of a drag. Returns whether script has prevented what follows, and what
    /// it has made of the rest.
    fn drag_event(&mut self, node: NodeId, name: &str, load: Transfer, access: TransferAccess, related: Option<NodeId>, mods: Mods) -> (bool, Transfer) {
        if !self.heard(&[name]) || !self.engine.doc(|d| d.is_alive(node) && connected(d, node)) {
            return (false, load);
        }
        let mouse = self.mouse_fields(0, 0, mods);
        let related = related.filter(|&n| self.engine.doc(|d| d.is_alive(n) && connected(d, n)));
        let event = TrustedEvent { related, ..TrustedEvent::new(name, EventData::Drag(mouse, load.clone(), access)) };
        let out = self.stir(|js| js.dispatch(node.into(), &event)).unwrap_or_default();
        (out.default_prevented, out.transfer.unwrap_or(load))
    }

    // ----- what is over the page -----

    /// Something is dragged, over this document or from it.
    pub(in crate::session) fn drag(&mut self, mut drag: Box<Drag>, mods: Mods, files: Vec<PickedFile>) {
        if self.is_dirty() {
            self.refresh();
        }
        match drag.step {
            Step::Going | Step::End => {
                let ends = drag.step == Step::End;
                if let Some(frame) = self.input.drags.frame.filter(|&f| self.frame(f).is_some()) {
                    self.drag_in_frame(frame, drag, mods, files);
                } else if let Some(source) = self.input.drags.source {
                    self.input.point = drag.point;
                    self.input.buttons = u8::from(!ends);
                    let load = Transfer { drop_effect: effects_name(drag.effect).to_owned(), effect_allowed: effects_name(drag.allowed).to_owned(), ..Transfer::default() };
                    self.drag_event(source, if ends { "dragend" } else { "drag" }, load, TransferAccess::Types, None, mods);
                }
                if ends {
                    self.input.buttons = 0;
                    self.input.drags = Drags::default();
                }
            }
            Step::Leave => {
                drag.items.clear();
                self.leave_drag(None, &drag, mods);
            }
            Step::Over => {
                // Whoever has sent it: before the drop nobody gets it.
                *drag = drag.hushed();
                self.input.point = drag.point;
                self.drag_over(drag, mods);
            }
            Step::Drop => {
                self.input.point = drag.point;
                self.drop_here(drag, mods, files);
            }
        }
    }

    fn drag_in_frame(&mut self, frame: NodeId, mut drag: Box<Drag>, mods: Mods, files: Vec<PickedFile>) {
        let Some(area) = self.frame_area(frame) else {
            // The browser waits for an answer.
            if matches!(drag.step, Step::Over | Step::Drop) {
                self.updates.push(Update::DragTold { effect: 0, dropped: drag.step == Step::Drop });
            }
            return;
        };
        drag.point = (drag.point.0 - area.x, drag.point.1 - area.y);
        self.order(frame, Order::Command(Command::Drag { drag, mods, files }));
    }

    /// What script may see of it before the drop.
    fn kinds_of(&self, drag: &Drag, effect: u8) -> Transfer {
        let files = drag.kinds.iter().map(|k| ChosenFile { mime: k.clone(), ..ChosenFile::default() }).collect();
        Transfer {
            items: drag.items.clone(),
            files,
            effect_allowed: effects_name(drag.allowed).to_owned(),
            drop_effect: effects_name(effect).to_owned(),
            ..Transfer::default()
        }
    }

    /// It is not over what it was over any more, but over `to`.
    fn leave_drag(&mut self, to: Option<NodeId>, drag: &Drag, mods: Mods) {
        self.input.drags.effect = 0;
        let Some(old) = self.input.drags.over.take() else { return };
        if self.frame(old).is_some() {
            let leave = Drag { step: Step::Leave, items: Vec::new(), ..drag.clone() };
            return self.drag_in_frame(old, Box::new(leave), mods, Vec::new());
        }
        let load = self.kinds_of(drag, 0);
        self.drag_event(old, "dragleave", load, TransferAccess::Types, to, mods);
    }

    fn drag_over(&mut self, drag: Box<Drag>, mods: Mods) {
        let usable = self.usable();
        let hit = self.hit(drag.point);
        let target = hit.map(|h| h.node).filter(|&n| self.engine.doc(|d| !is_blocked(d, usable.as_deref(), n)));
        let Some(target) = target.or_else(|| self.modal()) else {
            self.leave_drag(None, &drag, mods);
            return self.updates.push(Update::DragTold { effect: 0, dropped: false });
        };
        let old = self.input.drags.over;
        if self.frame(target).is_some() {
            if old != Some(target) {
                self.leave_drag(Some(target), &drag, mods);
                self.input.drags.over = Some(target);
            }
            // That says itself what it would do.
            return self.drag_in_frame(target, drag, mods, Vec::new());
        }
        let first = usual(drag.allowed, mods);
        if old != Some(target) {
            let load = self.kinds_of(&drag, first);
            self.drag_event(target, "dragenter", load, TransferAccess::Types, old.filter(|&o| self.frame(o).is_none()), mods);
            self.leave_drag(Some(target), &drag, mods);
            self.input.drags.over = Some(target);
        }
        let load = self.kinds_of(&drag, first);
        let (prevented, load) = self.drag_event(target, "dragover", load, TransferAccess::Types, None, mods);
        let effect = match prevented {
            true => effects(&load.drop_effect) & drag.allowed & (COPY | LINK | MOVE),
            false => self.takes_itself(target, &drag, mods),
        };
        (self.input.drags.effect, self.input.drags.by_script) = (effect, prevented);
        self.updates.push(Update::DragTold { effect, dropped: false });
    }

    /// The control for files, the field or the host that takes what is dropped on an element.
    fn taker_of(&self, target: NodeId, files: bool) -> Option<NodeId> {
        if files {
            let is_open = |n: NodeId| self.engine.doc(|d| forms::input_type(d, n).as_deref() == Some("file") && !forms::is_disabled(d, n));
            return Some(target).filter(|&n| is_open(n));
        }
        if let Some(field) = self.field_at(target) {
            let fixed = self.engine.doc(|d| d.attr_by_name(field, "readonly").is_some() || forms::is_disabled(d, field));
            return Some(field).filter(|_| !fixed);
        }
        self.host_of(target).map(|h| h.node)
    }

    /// What happens with it at an element if script does nothing: text goes into fields, files
    /// into controls for them.
    fn takes_itself(&self, target: NodeId, drag: &Drag, mods: Mods) -> u8 {
        let files = !drag.kinds.is_empty();
        if !files && !drag.items.iter().any(|(kind, _)| kind == PLAIN || kind == URLS || kind == HTML) {
            return 0;
        }
        let Some(taker) = self.taker_of(target, files) else { return 0 };
        let moves = self.input.drags.text_in == Some(taker) && !mods.alt && drag.allowed & MOVE != 0;
        if moves { MOVE } else { usual(drag.allowed, mods) }
    }

    fn drop_here(&mut self, mut drag: Box<Drag>, mods: Mods, files: Vec<PickedFile>) {
        let (over, effect, by_script) = (self.input.drags.over, self.input.drags.effect, self.input.drags.by_script);
        if let Some(frame) = over.filter(|&o| self.frame(o).is_some()) {
            self.input.drags.over = None;
            return self.drag_in_frame(frame, drag, mods, files);
        }
        let Some(target) = over.filter(|&o| effect != 0 && self.engine.doc(|d| d.is_alive(o) && connected(d, o))) else {
            drag.items.clear();
            self.leave_drag(None, &drag, mods);
            return self.updates.push(Update::DragTold { effect: 0, dropped: true });
        };
        (self.input.drags.over, self.input.drags.effect) = (None, 0);
        // Only now it is known to the page which files these are.
        let load = Transfer {
            files: if files.is_empty() {
                Vec::new()
            } else {
                self.tidy_files();
                let services = &mut *self.services.borrow_mut();
                let lent = &mut services.frames.desk.borrow_mut().lent;
                let told = services.files.offer(lent, self.security.origin(), &files);
                told
            },
            ..self.kinds_of(&Drag { kinds: Vec::new(), ..(*drag).clone() }, effect)
        };
        let old = std::mem::take(&mut self.input.buttons);
        let (prevented, out) = self.drag_event(target, "drop", load.clone(), TransferAccess::Read, None, mods);
        self.input.buttons = old;
        // What script has taken it for, it says there.
        let mut done = if prevented && by_script { effects(&out.drop_effect) & drag.allowed & (COPY | LINK | MOVE) } else { effect };
        if !prevented && !by_script && !self.drop_itself(target, drag.point, load, files, effect == MOVE) {
            done = 0;
        }
        self.updates.push(Update::DragTold { effect: done, dropped: true });
    }

    /// Does what the browser does with it. Returns whether there was anything to do.
    fn drop_itself(&mut self, target: NodeId, point: (f32, f32), load: Transfer, mut files: Vec<PickedFile>, moves: bool) -> bool {
        if !self.engine.doc(|d| d.is_alive(target) && connected(d, target)) {
            return false;
        }
        let Some(taker) = self.taker_of(target, !files.is_empty()) else { return false };
        if !files.is_empty() {
            // Only a field for folders takes what is in one.
            if self.engine.doc(|d| d.attr_by_name(taker, "webkitdirectory").is_none()) {
                files.retain(|f| f.within().is_none());
            }
            if files.is_empty() {
                return false;
            }
            let ask = ASKS.fetch_add(1, Ordering::Relaxed);
            self.input.choosing = Some((ask, taker));
            self.take_files(ask, files);
            return true;
        }
        let Some(text) = words_of(&load.items) else { return false };
        // What is selected here is what is dragged only if it was dragged from here.
        let moves = moves && self.input.drags.text_in == Some(taker);
        if self.engine.doc(|d| forms::text_kind(d, taker)).is_none() {
            return self.drop_in_host(target, point, text, load, moves);
        }
        let old = self.input.edit.as_ref().filter(|e| moves && e.node == taker).map(|e| e.text.selection());
        self.input.by_key = false;
        self.set_focus(Some(taker));
        self.led_to(Some(taker));
        if self.input.edit.as_ref().is_none_or(|e| e.node != taker) {
            return false;
        }
        self.place_caret(point, false);
        let Some(mut at) = self.input.edit.as_ref().map(|e| e.text.caret()) else { return false };
        if let Some(old) = old {
            if old.start <= at && at <= old.end {
                self.edit_caret(|t| t.select(old.start, old.end));
                return false;
            }
            let length = |s: &Self| s.input.edit.as_ref().map_or(0, |e| e.text.text().len());
            let before = length(self);
            self.change_text("deleteByDrag", None, |t| {
                t.select(old.start, old.end);
                t.insert("");
            });
            if at > old.end {
                at = at.saturating_sub(before.saturating_sub(length(self)));
            }
        }
        self.change_text("insertFromDrop", Some(&text), |t| {
            t.place(at, false);
            t.insert(&text);
            let end = t.caret();
            t.select(at.min(end), end);
        });
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_field_takes() {
        let items = |all: &[(&str, &str)]| all.iter().map(|(k, d)| (k.to_string(), d.to_string())).collect::<Vec<_>>();
        assert_eq!(words_of(&items(&[(URLS, "# a\r\nhttp://a.test/\r\n"), (HTML, "x")])).as_deref(), Some("http://a.test/"));
        assert_eq!(words_of(&items(&[(URLS, "http://a.test/"), (PLAIN, "a b")])).as_deref(), Some("a b"));
        assert_eq!(words_of(&items(&[("x/y", "a")])), None);
        assert_eq!(excerpt(&"ab \n ".repeat(100)).len(), MOST_LETTERS);
    }

    #[test]
    fn the_usual_effect() {
        let alt = Mods { alt: true, ..Mods::default() };
        assert_eq!(usual(COPY | LINK | MOVE, Mods::default()), COPY);
        assert_eq!((usual(LINK | MOVE, Mods::default()), usual(MOVE, alt), usual(0, alt)), (LINK, MOVE, 0));
    }
}
