//! Restart drafts come only from typing, never from scripts or autofill.
use super::*;
use lean_ipc::{Reader, Writer};
use std::collections::HashMap;
use std::time::{Duration, Instant};

const FIELDS: usize = 32;
const TEXT: usize = 8192;
const NAME: usize = 128;
const TOTAL: usize = 16 << 10;

#[derive(Default)]
pub(super) struct Drafts {
    typed: Vec<Typed>,
    // Validate only our fields after mutations. Only structural changes
    // or a newly typed field require a walk to locate their indices.
    revisions: (u64, u64),
    next: Option<Instant>,
    pending: bool,
    enabled: bool,
    changed: bool,
}

struct Typed {
    node: NodeId,
    text: String,
    form: Option<NodeId>,
    name: [String; 4],
    index: Option<usize>,
}

pub(super) fn controls(d: &Document) -> impl Iterator<Item = NodeId> + '_ {
    below(d, d.root()).take(20_000).filter(|&n| {
        d.is_html_element(n) && matches!(d.tag(n), Some(a::INPUT | a::SELECT | a::TEXTAREA))
    })
}

pub(super) fn safe(d: &Document, n: NodeId) -> bool {
    if d.holds_password(n) || forms::is_disabled(d, n) || d.attr_by_name(n, "readonly").is_some() {
        return false;
    }
    if d.tag(n) != Some(a::TEXTAREA)
        && !matches!(forms::input_type(d, n).as_deref(), Some("text" | "search"))
    {
        return false;
    }
    for node in Some(n).into_iter().chain(forms::form_of(d, n)) {
        if d.attr_by_name(node, "autocomplete")
            .is_some_and(|s| !s.trim().eq_ignore_ascii_case("on"))
        {
            return false;
        }
    }
    for key in [a::NAME, a::ID, a::TYPE] {
        let raw = d.attr(n, key).unwrap_or("");
        if raw.len() > NAME {
            return false;
        }
        let label = raw.to_ascii_lowercase();
        if [
            "pass", "pwd", "pin", "secret", "token", "otp", "code", "card", "cvc", "cvv", "cc-",
            "iban", "ssn", "kennwort", "tan-",
        ]
        .iter()
        .any(|s| label.contains(*s))
        {
            return false;
        }
    }
    true
}

impl PageSession<'_> {
    /// Enables draft reporting for a page in an encrypted profile.
    pub fn enable_drafts(&mut self) {
        self.frost.drafts.enabled = true;
    }

    pub(in crate::session) fn note_draft(&mut self, node: NodeId, text: &str) {
        let drafts = &mut self.frost.drafts;
        if !drafts.enabled {
            return;
        }
        let old = drafts.typed.len();
        let index = drafts
            .typed
            .iter()
            .find(|t| t.node == node)
            .and_then(|t| t.index);
        drafts.typed.retain(|t| t.node != node);
        let field = (!text.is_empty() && text.len() <= TEXT)
            .then(|| {
                self.engine.doc(|d| {
                    safe(d, node).then(|| Typed {
                        node,
                        text: text.to_owned(),
                        form: forms::form_of(d, node),
                        name: name_of(d, node),
                        index,
                    })
                })
            })
            .flatten();
        if let Some(field) = field {
            while drafts.typed.len() >= FIELDS
                || drafts.typed.iter().map(|t| t.text.len()).sum::<usize>() + text.len() > TOTAL
            {
                drafts.typed.remove(0);
            }
            drafts.typed.push(field);
            drafts.changed = true;
        } else if old != drafts.typed.len() {
            drafts.changed = true;
            drafts.next = None;
        }
    }

    pub(in crate::session) fn reset_drafts(&mut self, nodes: &[NodeId]) {
        let drafts = &mut self.frost.drafts;
        let old = drafts.typed.len();
        drafts.typed.retain(|t| !nodes.contains(&t.node));
        if old != drafts.typed.len() {
            drafts.changed = true;
            drafts.next = None;
        }
    }

    pub(in crate::session) fn drafts_moved(&mut self) {
        let drafts = &mut self.frost.drafts;
        drafts.changed |= !drafts.typed.is_empty();
        drafts.next = None;
    }

    /// When a burst of typing needs another recovery update.
    pub fn drafts_due(&self) -> Option<Instant> {
        let drafts = &self.frost.drafts;
        drafts
            .next
            .filter(|_| drafts.pending && !self.frost.is_asleep())
    }

    /// Updated text for encrypted session recovery. Empty bytes clear an older draft.
    pub fn take_drafts(&mut self) -> Option<Vec<u8>> {
        self.take_drafts_at(Instant::now())
    }

    pub(super) fn take_drafts_at(&mut self, now: Instant) -> Option<Vec<u8>> {
        if self.frost.is_asleep() {
            return None;
        }
        let drafts = &mut self.frost.drafts;
        if !drafts.changed && drafts.typed.is_empty() {
            return None;
        }
        self.engine.doc(|d| {
            let revisions = d.revisions();
            if revisions != drafts.revisions || drafts.typed.iter().any(|t| t.index.is_none()) {
                let old = drafts.typed.len();
                drafts.typed.retain(|t| {
                    d.is_alive(t.node)
                        && crate::session::connected(d, t.node)
                        && safe(d, t.node)
                        && forms::form_of(d, t.node) == t.form
                        && name_of(d, t.node) == t.name
                        && forms::value(d, t.node) == t.text
                });
                if revisions.1 != drafts.revisions.1
                    || drafts.typed.iter().any(|t| t.index.is_none())
                {
                    let mut wanted: HashMap<_, _> =
                        drafts.typed.iter_mut().map(|t| (t.node, t)).collect();
                    if !wanted.is_empty() {
                        for (i, n) in controls(d).enumerate() {
                            if let Some(t) = wanted.remove(&n) {
                                drafts.changed |= t.index != Some(i);
                                t.index = Some(i);
                                if wanted.is_empty() {
                                    break;
                                }
                            }
                        }
                    }
                    for t in wanted.into_values() {
                        t.index = None;
                    }
                    drafts.typed.retain(|t| t.index.is_some());
                }
                if old != drafts.typed.len() {
                    drafts.changed = true;
                    drafts.next = None;
                }
                drafts.revisions = revisions;
            }
        });
        if !drafts.changed {
            return None;
        }
        if !drafts.typed.is_empty() && drafts.next.is_some_and(|at| now < at) {
            drafts.pending = true;
            return None;
        }
        drafts.pending = false;
        drafts.changed = false;
        if drafts.typed.is_empty() {
            drafts.next = None;
            return Some(Vec::new());
        }
        drafts.next = Some(now + Duration::from_millis(150));
        let mut out = Writer::default();
        out.list(&drafts.typed, |w, t| {
            w.u32(t.index.unwrap_or_default() as u32);
            for part in &t.name {
                w.text(part);
            }
            w.text(&t.text);
        });
        Some(out.finish())
    }
}

impl FormValue {
    /// Reads a bounded restart draft. The destination is checked again by restore_form.
    pub fn drafts(bytes: &[u8]) -> Vec<Self> {
        let mut r = Reader::new(bytes);
        let fields = r.list(FIELDS, "drafts", |r| {
            let index = r.u32()? as usize;
            let mut name = <[String; 4]>::default();
            for part in &mut name {
                r.text(NAME, "field")?.clone_into(part);
            }
            let state = ControlState::Text(r.text(TEXT, "draft")?.to_owned());
            Ok(Self {
                restart: true,
                index,
                name,
                state,
            })
        });
        fields
            .ok()
            .filter(|_| r.finish().is_ok())
            .unwrap_or_default()
    }

    /// Restart values must retain their extra checks in the receiving process.
    pub fn is_draft(&self) -> bool {
        self.restart
    }
}
