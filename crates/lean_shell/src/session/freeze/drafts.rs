//! Restart drafts come only from typing, never from scripts or autofill.
use super::*;
use lean_ipc::{Reader, Writer};

const FIELDS: usize = 32;
const TEXT: usize = 8192;
const NAME: usize = 128;
const TOTAL: usize = 16 << 10;

#[derive(Default)]
pub(super) struct Drafts {
    typed: Vec<(NodeId, String)>,
    enabled: bool,
    changed: bool,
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
        drafts.typed.retain(|(n, _)| *n != node);
        if !text.is_empty() && text.len() <= TEXT && self.engine.doc(|d| safe(d, node)) {
            while drafts.typed.len() >= FIELDS
                || drafts.typed.iter().map(|t| t.1.len()).sum::<usize>() + text.len() > TOTAL
            {
                drafts.typed.remove(0);
            }
            drafts.typed.push((node, text.to_owned()));
            drafts.changed = true;
        } else {
            drafts.changed |= old != drafts.typed.len();
        }
    }

    pub(in crate::session) fn reset_drafts(&mut self, nodes: &[NodeId]) {
        let drafts = &mut self.frost.drafts;
        let old = drafts.typed.len();
        drafts.typed.retain(|(n, _)| !nodes.contains(n));
        drafts.changed |= old != drafts.typed.len();
    }

    /// Updated text for encrypted session recovery. Empty bytes clear an older draft.
    pub fn take_drafts(&mut self) -> Option<Vec<u8>> {
        if self.frost.is_asleep() || !std::mem::take(&mut self.frost.drafts.changed) {
            return None;
        }
        let typed = &self.frost.drafts.typed;
        Some(self.engine.doc(|d| {
            let fields: Vec<_> = controls(d)
                .enumerate()
                .filter_map(|(i, n)| {
                    let (_, text) = typed.iter().find(|(node, _)| *node == n)?;
                    (safe(d, n) && forms::value(d, n) == *text).then(|| (i, name_of(d, n), text))
                })
                .collect();
            if fields.is_empty() {
                return Vec::new();
            }
            let mut out = Writer::default();
            out.list(&fields, |w, (i, name, text)| {
                w.u32(*i as u32);
                for part in name {
                    w.text(part);
                }
                w.text(text);
            });
            out.finish()
        }))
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
