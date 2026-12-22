//! Pages that nobody looks at: when they may be frozen, what they give up for
//! it, and what is kept of a page that is dropped altogether.
//!
//! A frozen page keeps its document and its scripts, with everything they
//! refer to. Styles, boxes and style sheets are dropped, as they can be made
//! again from the document and the texts of the sheets, which are compressed.
//! That happens when the page is shown again.

use lean_dom::{atoms as a, Document, NodeId};
use lean_mem::{Codec, CompressedStr, HotBlocks};
use lean_style::SheetSet;

use super::forms::{self, TextKind};
use super::{Before, Engine, PageSession, Update};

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

/// What a frozen page has put aside.
#[derive(Default)]
pub(super) struct Frost {
    /// Texts of style sheets by URL.
    sheets: Vec<(String, CompressedStr)>,
    /// Styles and layout are gone, and nothing makes new ones.
    pub(super) bare: bool,
}

/// Something that is asked of the scripts: whether anything plays.
const PLAYING: &str = "[...document.querySelectorAll('audio,video')].some(m=>!m.paused&&!m.ended)";

fn name_of(doc: &Document, node: NodeId) -> [String; 4] {
    let attr = |name| doc.attr(node, name).unwrap_or("").to_owned();
    [doc.tag_name(node).unwrap_or("").to_owned(), attr(a::TYPE), attr(a::NAME), attr(a::ID)]
}

fn all_controls(doc: &Document) -> Vec<NodeId> {
    doc.descendants(doc.root())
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
        Some(TextKind::Password) => false,
        Some(_) => true,
        None => forms::input_type(doc, node).is_some_and(|t| t == "range" || t == "color"),
    };
    kept.then(|| ControlState::Text(forms::value(doc, node)))
}

impl PageSession<'_> {
    /// Why the page must stay as it is, if there is a reason.
    pub fn hold(&mut self) -> Option<Hold> {
        let connected = matches!(&self.engine, Engine::Live(l) if l.is_connected());
        if self.is_fetching() || connected {
            return Some(Hold::Fetching);
        }
        if self.updates.iter().any(|u| matches!(u, Update::Navigate { .. } | Update::Reload(_))) {
            return Some(Hold::Leaving);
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
        let media = |doc: &Document| {
            doc.descendants(doc.root()).any(|n| matches!(doc.tag_name(n), Some("audio" | "video")))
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
        self.drop_caches();
        self.strip();
        if let Engine::Live(l) = &mut self.engine {
            l.set_activity(lean_js::Activity::Frozen);
            l.low_memory(lean_js::MemoryPressure::Critical);
        }
        self.engine.edit(|doc| doc.shrink_to_fit());
        self.frozen = true;
    }

    /// Drops styles and boxes, and the style sheets if there are texts to make
    /// them from again.
    fn strip(&mut self) {
        {
            let v = &mut *self.view.borrow_mut();
            (v.styles, v.layout, v.old) = (None, None, None);
            (v.style_version, v.layout_version) = (None, None);
        }
        self.rects.take();
        if let Engine::Live(_) = self.engine {
            let services = &mut *self.services.borrow_mut();
            services.sheets = SheetSet::default();
            services.signature = 0;
            for (url, css) in &mut services.css {
                if let Some(css) = css {
                    let text = std::mem::take(&mut css.text);
                    self.frost.sheets.push((url.clone(), CompressedStr::new(Codec::Dense, &text)));
                }
            }
            self.before = self.before.is_some().then(Before::default);
        }
        self.frost.bare = true;
        self.pending.all = true;
        self.pending.layout = true;
    }

    /// Takes back what a frozen page has put aside. Styles and boxes follow
    /// with the next [`refresh`](Self::refresh).
    pub(super) fn thaw(&mut self) {
        if !std::mem::take(&mut self.frost.bare) {
            return;
        }
        let services = &mut *self.services.borrow_mut();
        let hot = HotBlocks::new(0);
        for (url, text) in std::mem::take(&mut self.frost.sheets) {
            if let Some(Some(css)) = services.css.get_mut(&url) {
                css.text = text.get(&hot, 0..text.len()).map(|t| t.to_string()).unwrap_or_default();
            }
        }
        if let Some(before) = &mut self.before {
            self.engine.doc(|d| before.put_tree(d, d.root()));
        }
    }

    /// The controls that the user has changed, for a page that is dropped and
    /// loaded again later. Passwords are not among them.
    pub fn form_values(&self) -> Vec<FormValue> {
        self.engine.doc(|doc| {
            let changed = |node: &NodeId| {
                self.defaults.iter().any(|(n, _)| {
                    n == node || doc.is_alive(*n) && doc.ancestors(*n).any(|above| above == *node)
                })
            };
            let all = all_controls(doc).into_iter().enumerate();
            all.filter(|(_, n)| changed(n))
                .filter_map(|(index, n)| Some(FormValue { index, name: name_of(doc, n), state: state_of(doc, n)? }))
                .collect()
        })
    }

    /// Fills in controls as they were. Returns those that are not there, as a
    /// script may still make them.
    pub fn restore_form(&mut self, values: Vec<FormValue>) -> Vec<FormValue> {
        let mut missing = Vec::new();
        for v in values {
            let node = self.engine.doc(|doc| {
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
                    self.remember(node);
                    if self.engine.doc(|d| forms::text_kind(d, node)) == Some(TextKind::Area) {
                        self.write_area(node, text);
                    } else {
                        self.set_attr(node, "value", Some(text));
                    }
                }
                ControlState::Checked(on) => {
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
