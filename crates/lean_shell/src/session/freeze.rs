//! Pages that nobody looks at: when they may be frozen, what they give up for
//! it, and what is kept of a page that is dropped altogether.
//!
//! A frozen page keeps its document and its scripts, with everything they
//! refer to; the document is packed. Style sheets are dropped, as they can be
//! made again from their texts, which are compressed. Styles and boxes stay if
//! they are up to date, so that the page can be painted at once when it is
//! shown again. If memory is short they go too, and are made again then.
//!
//! Nothing may read a packed document. Everything that a session is asked for
//! either does without it or unpacks it first, and no script runs. In debug
//! builds a read is an error. A document whose engine others share, as those of
//! frames do, stays as it is: a collection of one looks at all.

use lean_dom::{atoms as a, Document, NodeId};
use lean_ipc::rest;
use lean_sys::FrozenArenas;

use super::forms::{self, TextKind};
use super::{above, below, Before, Engine, PageSession, Probe, Update};

mod drafts;

/// Why a page must not be frozen or dropped now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hold {
    /// Something is on its way from the network: the page itself, its parts,
    /// or an answer that a script waits for. Or something may come at any time,
    /// as a `WebSocket` or an `EventSource` is open.
    Fetching,
    /// The page is about to be left, for example by a form that was sent.
    Leaving,
    /// Text was typed into a field and is still there.
    Edited,
    /// Sound or a video is playing.
    Playing,
}

/// The state of a control that the user has changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FormValue {
    /// Restart drafts need stricter matching than in-memory discard.
    restart: bool,
    /// Where it is among the controls of the document.
    index: usize,
    /// Tag, type, name and id, to know it again.
    name: [String; 4],
    state: ControlState,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ControlState {
    Text(String),
    Checked(bool),
    /// The selected ones of its options.
    Chosen(Vec<usize>),
}

/// On its way between a page in a process of its own and the browser.
impl From<FormValue> for rest::Field {
    fn from(v: FormValue) -> rest::Field {
        let number = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
        let state = match v.state {
            ControlState::Text(text) => rest::State::Text(text),
            ControlState::Checked(on) => rest::State::Checked(on),
            ControlState::Chosen(which) => rest::State::Chosen(which.into_iter().map(number).collect()),
        };
        rest::Field { index: number(v.index), name: v.name, state }
    }
}

impl From<rest::Field> for FormValue {
    fn from(f: rest::Field) -> FormValue {
        let state = match f.state {
            rest::State::Text(text) => ControlState::Text(text),
            rest::State::Checked(on) => ControlState::Checked(on),
            rest::State::Chosen(which) => ControlState::Chosen(which.into_iter().map(|n| n as usize).collect()),
        };
        FormValue { restart: false, index: f.index as usize, name: f.name, state }
    }
}

impl From<Hold> for rest::Hold {
    fn from(hold: Hold) -> rest::Hold {
        match hold {
            Hold::Fetching => rest::Hold::Fetching,
            Hold::Leaving => rest::Hold::Leaving,
            Hold::Edited => rest::Hold::Edited,
            Hold::Playing => rest::Hold::Playing,
        }
    }
}

impl From<rest::Hold> for Hold {
    fn from(hold: rest::Hold) -> Hold {
        match hold {
            rest::Hold::Fetching => Hold::Fetching,
            rest::Hold::Leaving => Hold::Leaving,
            rest::Hold::Edited => Hold::Edited,
            rest::Hold::Playing => Hold::Playing,
        }
    }
}

/// What a frozen page has put aside.
#[derive(Default)]
pub(super) struct Frost {
    /// Styles and layout are gone, and nothing makes new ones.
    pub(super) bare: bool,
    /// The contents of the document, if it is packed.
    pub(super) packed: Option<FrozenArenas>,
    /// Something has to follow when the page goes on.
    asleep: bool,
    drafts: drafts::Drafts,
}

impl Frost {
    pub(super) fn is_asleep(&self) -> bool {
        self.asleep
    }
}

/// Something that is asked of the scripts: whether anything plays.
/// Those without sound may stop with the page.
const PLAYING: &str =
    "[...document.querySelectorAll('audio,video')].some(m=>!m.paused&&!m.ended&&!m.muted&&m.volume>0)";

fn name_of(doc: &Document, node: NodeId) -> [String; 4] {
    let attr = |name| doc.attr(node, name).unwrap_or("").to_owned();
    [doc.tag_name(node).unwrap_or("").to_owned(), attr(a::TYPE), attr(a::NAME), attr(a::ID)]
}

fn all_controls(doc: &Document) -> Vec<NodeId> {
    below(doc, doc.root())
        .filter(|&n| doc.is_html_element(n) && matches!(doc.tag(n), Some(a::INPUT | a::SELECT | a::TEXTAREA)))
        .collect()
}

/// The state of a control. `None` for those whose value is not kept: secrets,
/// and what the user cannot change.
fn state_of(doc: &Document, node: NodeId) -> Option<ControlState> {
    if doc.tag(node) == Some(a::SELECT) {
        let options = forms::options(doc, node);
        let selected = options.iter().enumerate().filter(|(_, o)| doc.attr(**o, a::SELECTED).is_some());
        return Some(ControlState::Chosen(selected.map(|(i, _)| i).collect()));
    }
    if forms::is_checkable(doc, node) {
        return Some(ControlState::Checked(doc.attr(node, a::CHECKED).is_some()));
    }
    let kept = match forms::text_kind(doc, node) {
        // Also one that the page shows.
        _ if doc.holds_password(node) => false,
        Some(_) => true,
        None => forms::input_type(doc, node).is_some_and(|t| t == "range" || t == "color"),
    };
    kept.then(|| ControlState::Text(forms::value(doc, node)))
}

impl PageSession<'_> {
    /// Why the page must stay as it is, if there is a reason.
    pub fn hold(&mut self) -> Option<Hold> {
        let connected = matches!(&self.engine, Engine::Live(l) if l.is_connected());
        if self.is_fetching() || connected || self.pending(std::time::Duration::ZERO).locks > 0 {
            return Some(Hold::Fetching);
        }
        if self.updates.iter().any(|u| matches!(u, Update::Navigate { .. } | Update::Reload(_))) {
            return Some(Hold::Leaving);
        }
        // Frames answer asynchronously, even after the parent has packed.
        if self.services.borrow().frames.is_held() {
            return Some(Hold::Edited);
        }
        if self.frost.packed.is_some() {
            // What was typed or plays would have kept it from that.
            return None;
        }
        // Its fields would not show what is put back into them.
        if self.paper_touched() || self.input.is_choosing() || !self.services.borrow().files.is_empty() {
            return Some(Hold::Edited);
        }
        let edited = self.engine.doc(|doc| {
            self.defaults.iter().any(|(node, (value, ..))| {
                doc.is_alive(*node)
                    && forms::text_kind(doc, *node).is_some()
                    && forms::value(doc, *node) != value.as_deref().unwrap_or("")
            })
        });
        if edited {
            return Some(Hold::Edited);
        }
        // Also without sound.
        if self.stage.is_small() {
            return Some(Hold::Playing);
        }
        // Also players that are in no document: `new Audio()`.
        if matches!(&self.engine, Engine::Live(l) if !self.frozen && l.is_heard()) {
            return Some(Hold::Playing);
        }
        let media = |doc: &Document| {
            below(doc, doc.root()).any(|n| matches!(doc.tag_name(n), Some("audio" | "video")))
        };
        let media = self.engine.doc(media);
        match &mut self.engine {
            // While frozen, no script runs, so nothing has started since.
            Engine::Live(l) if media && !self.frozen => {
                let playing = l.eval(PLAYING).is_ok_and(|v| v.to_string() == "true");
                self.after_script();
                playing.then_some(Hold::Playing)
            }
            _ => None,
        }
    }

    /// Stop a hidden page before collecting its fields. A frame on another
    /// thread can still be processing the stop, so check the whole group.
    pub fn discard_hold(&mut self) -> Option<Hold> {
        if self.visible {
            return Some(Hold::Leaving);
        }
        self.freeze();
        self.hold().or_else(|| {
            (!self.frozen || !self.services.borrow().frames.seat.group.may_discard()).then_some(Hold::Fetching)
        })
    }

    /// Stops timers and the network until the page is shown again, and gives
    /// back the memory that is not needed for that. If there is a reason not
    /// to, the time until the next attempt starts again.
    pub(super) fn freeze(&mut self) {
        if self.frozen {
            return;
        }
        if self.hold().is_some() {
            self.hidden_since = std::time::Instant::now();
            return;
        }
        self.services.borrow().frames.freeze();
        self.view.borrow().images.canvases.borrow_mut().trim();
        if let Engine::Live(l) = &mut self.engine {
            // Guests share this thread. Once the parent stops there is no
            // next turn to deliver their visibility and freeze orders.
            if self.services.borrow().frames.has_guests() {
                l.step_guests(std::time::Instant::now());
            }
            l.set_activity(lean_js::Activity::Frozen);
        }
        self.frozen = true;
        self.put_aside(true);
    }

    /// The part of [`freeze`](Self::freeze) that comes again when something was
    /// asked of the frozen page. `first` collects what scripts have left.
    pub(super) fn put_aside(&mut self, first: bool) {
        self.drop_caches();
        let current = !self.is_outdated() && !self.frost.bare && {
            let v = self.view.borrow();
            v.layout.is_some() && v.styles.is_some()
        };
        if current {
            self.pack_sheets();
        } else {
            self.strip();
        }
        self.frost.asleep = true;
        if let (Engine::Live(l), true) = (&mut self.engine, first) {
            l.low_memory(lean_js::MemoryPressure::Critical);
        }
        self.engine.edit(|doc| doc.shrink_to_fit());
        if !self.is_framed() && !self.services.borrow().frames.has_guests() {
            self.pack();
        }
    }

    fn pack(&mut self) {
        self.frost.packed = Some(self.engine.edit(|doc| FrozenArenas::freeze(doc)));
    }

    /// Makes the document readable again.
    pub(super) fn unpack(&mut self) -> bool {
        let Some(packed) = self.frost.packed.take() else { return false };
        let result = self.engine.edit(|doc| packed.thaw(doc));
        // Only broken memory can cause an error; the page is empty then.
        debug_assert!(result.is_ok());
        if result.is_err() {
            self.engine.edit(|doc| *doc = Document::new());
            self.updates.push(Update::Reload(self.security.space()));
        }
        true
    }

    /// Drops the style sheets if there are texts to make them from again.
    fn pack_sheets(&mut self) {
        if let Engine::Live(_) = self.engine {
            self.services.borrow_mut().pack_sheets();
            let v = &mut *self.view.borrow_mut();
            (v.style_version, v.layout_version) = (None, None);
            v.index.clear();
            self.before = self.before.is_some().then(Before::default);
        }
    }

    /// Drops styles and boxes of a frozen page. Returns the bytes freed.
    pub(super) fn drop_layout(&mut self) -> usize {
        if self.frost.bare {
            return 0;
        }
        let bytes = {
            let v = self.view.borrow();
            v.styles.as_ref().map_or(0, |s| s.memory_usage().total()) + v.layout.as_ref().map_or(0, |l| l.memory_usage())
        };
        self.strip();
        bytes
    }

    /// Drops styles and boxes too.
    fn strip(&mut self) {
        {
            let v = &mut *self.view.borrow_mut();
            v.index.clear();
            (v.styles, v.layout, v.old) = (None, None, None);
        }
        self.pack_sheets();
        self.frost.bare = true;
        self.pending.all = true;
        self.pending.layout = true;
    }

    /// Takes back what a frozen page has put aside. Styles and boxes that are
    /// gone follow with the next [`refresh`](Self::refresh).
    pub(super) fn thaw(&mut self) {
        if !std::mem::take(&mut self.frost.asleep) {
            return;
        }
        self.unpack();
        if !std::mem::take(&mut self.frost.bare) {
            // The same as before, by another number.
            self.version(Probe::Edited);
        }
        if let Some(before) = &mut self.before {
            self.engine.doc(|d| before.put_tree(d, d.root()));
        }
    }

    /// The controls that the user has changed, for a page that is dropped and
    /// loaded again later. Passwords are not among them.
    pub fn form_values(&mut self) -> Vec<FormValue> {
        let packed = self.unpack();
        let values = self.engine.doc(|doc| {
            let changed = |node: &NodeId| {
                self.defaults.iter().any(|(n, _)| {
                    n == node || doc.is_alive(*n) && above(doc, *n).any(|a| a == *node)
                })
            };
            let all = all_controls(doc).into_iter().enumerate();
            all.filter(|(_, n)| changed(n))
                .filter_map(|(index, n)| Some(FormValue { restart: false, index, name: name_of(doc, n), state: state_of(doc, n)? }))
                .collect()
        });
        if packed {
            self.pack();
        }
        values
    }

    /// Fills in controls as they were. Returns those that are not there, as a
    /// script may still make them.
    pub fn restore_form(&mut self, values: Vec<FormValue>) -> Vec<FormValue> {
        self.thaw();
        let mut missing = Vec::new();
        for v in values {
            let node = self.engine.doc(|doc| {
                if v.restart {
                    return drafts::controls(doc).nth(v.index)
                        .filter(|&n| drafts::safe(doc, n) && name_of(doc, n) == v.name);
                }
                let all = all_controls(doc);
                let same = |n: &&NodeId| name_of(doc, **n) == v.name;
                let named = !v.name[2].is_empty() || !v.name[3].is_empty();
                all.get(v.index).filter(same).or_else(|| all.iter().filter(|_| named).find(same)).copied()
            });
            let Some(node) = node else {
                missing.push(v);
                continue;
            };
            match &v.state {
                ControlState::Text(text) => {
                    if v.restart {
                        self.note_draft(node, text);
                    }
                    self.remember(node);
                    if self.engine.doc(|d| forms::text_kind(d, node)) == Some(TextKind::Area) {
                        self.write_area(node, text);
                    } else {
                        self.set_value(node, Some(text));
                    }
                }
                ControlState::Checked(on) => {
                    if self.bridge.is_some()
                        && self
                            .engine
                            .doc(|d| forms::input_type(d, node).as_deref() == Some("radio"))
                    {
                        self.point_at(node);
                        self.call("beforeRadio()");
                    }
                    self.remember(node);
                    self.set_attr(node, "checked", on.then_some(""));
                }
                ControlState::Chosen(which) => {
                    for (i, option) in self.engine.doc(|d| forms::options(d, node)).into_iter().enumerate() {
                        self.remember(option);
                        self.set_attr(option, "selected", which.contains(&i).then_some(""));
                    }
                }
            }
        }
        missing
    }
}

#[cfg(test)]
#[path = "freeze_tests.rs"]
mod tests;
