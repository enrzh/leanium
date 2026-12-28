//! Text only. A round trip grants no right to replace what a script wrote meanwhile.
use super::{PageSession, StyleChange};
use lean_dom::{Document, NodeId};
use lean_style::{Display, Visibility};
use std::collections::HashMap;

/// One outstanding request. Node identities never leave the browser.
#[derive(Default)]
pub struct Batch(Vec<(NodeId, String)>);

impl Batch {
    /// Plain text, with surrounding whitespace reserved for the layout.
    pub fn words(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(|(_, s)| s.trim())
    }
}

#[derive(Default)]
pub(super) struct Originals {
    saved: HashMap<NodeId, (String, String)>,
    bytes: usize,
    attempts: usize,
}

impl Originals {
    pub(super) fn memory(&self) -> usize {
        self.bytes + self.saved.capacity() * std::mem::size_of::<(NodeId, String, String)>()
    }
}

fn eligible(d: &Document, n: NodeId, restoring: bool) -> bool {
    if !d.is_alive(n) || !d.is_text(n) {
        return false;
    }
    let mut at = n;
    for _ in 0..96 {
        let Some(p) = d.parent(at) else { return false };
        if p == d.root() {
            return true;
        }
        if matches!(
            d.tag_name(p),
            Some(
                "head"
                    | "script"
                    | "style"
                    | "template"
                    | "noscript"
                    | "textarea"
                    | "select"
                    | "option"
                    | "iframe"
                    | "canvas"
                    | "code"
                    | "pre"
                    | "svg"
                    | "math"
                    | "title"
            )
        ) || d.attr_by_name(p, "contenteditable").is_some()
        {
            return false;
        }
        if !restoring
            && (d
                .attr_by_name(p, "translate")
                .is_some_and(|v| v.eq_ignore_ascii_case("no"))
                || d.attr_by_name(p, "class").is_some_and(|v| {
                    v.len() > 8192 || v.split_ascii_whitespace().any(|c| c == "notranslate")
                })
                || d.attr_by_name(p, "hidden").is_some())
        {
            return false;
        }
        at = p;
    }
    false
}

impl PageSession<'_> {
    /// Visible blocks first, then the rest in document order. Called on a laid-out page.
    pub fn translation_batch(&self) -> Batch {
        if self.is_frozen()
            || self.translations.attempts >= 8192
            || self.translations.bytes >= 4 << 20
        {
            return Batch::default();
        }
        let (x, y) = self.scroll();
        let bottom = y + self.height();
        let v = self.view.borrow();
        self.engine.doc(|d| {
            let mut rows = Vec::new();
            let Some(layout) = &v.layout else {
                return Batch::default();
            };
            let boxes = layout.text_boxes();
            let right = x + v.viewport().width;
            let mut visible = false;
            let mut bytes = 0;
            for n in d
                .descendants(d.root())
                .take(100_000)
                .filter(|&n| d.is_text(n))
            {
                let Some(t) = d.text(n).filter(|s| s.len() <= 8192 && !s.contains('\0')) else {
                    continue;
                };
                if self
                    .translations
                    .saved
                    .get(&n)
                    .is_some_and(|(_, last)| last == t)
                    || !t.chars().any(char::is_alphabetic)
                    || !eligible(d, n, false)
                {
                    continue;
                }
                let Some(p) = d.parent(n) else { continue };
                let Some(style) = v.styles.as_ref().and_then(|s| s.get(p)) else {
                    continue;
                };
                if style.layout.display == Display::None
                    || style.text.visibility != Visibility::Visible
                {
                    continue;
                }
                let Some(r) = boxes.get(&(n.index() as u32)) else {
                    continue;
                };
                let near = r.y < bottom && r.y + r.height > y && r.x < right && r.x + r.width > x;
                // Do not make a short visible paragraph wait for a long page.
                if near && !visible {
                    visible = true;
                    rows.clear();
                    bytes = 0;
                }
                if visible && !near {
                    continue;
                }
                if rows.len() == 64 || bytes + t.len() > 32768 {
                    if visible {
                        break;
                    }
                    continue;
                }
                rows.push((n, t));
                bytes += t.len();
            }
            Batch(rows.into_iter().map(|(n, t)| (n, t.to_owned())).collect())
        })
    }

    /// Reflow through the same text invalidations as a script edit. None restores originals.
    pub fn translate_text(&mut self, answer: Option<(Batch, Vec<String>)>) {
        if self.is_frozen() {
            return;
        }
        let restoring = answer.is_none();
        let saved = &mut self.translations;
        let changes = &mut self.pending.changes;
        self.engine.edit(|d| {
            let mut replace = |n, expected: &str, value: &str| {
                if eligible(d, n, restoring)
                    && d.text(n) == Some(expected)
                    && d.set_text(n, value).is_ok()
                {
                    changes.push(StyleChange::Text { node: n });
                    true
                } else {
                    false
                }
            };
            let Some((batch, words)) = answer else {
                for (n, (old, new)) in std::mem::take(saved).saved {
                    if new != old {
                        replace(n, &new, &old);
                    }
                }
                return;
            };
            if batch.0.len() != words.len() {
                return;
            }
            for ((n, old), word) in batch.0.into_iter().zip(words) {
                if saved.attempts >= 8192 || saved.bytes >= 4 << 20 {
                    break;
                }
                saved.attempts = saved.attempts.saturating_add(1);
                if word.len() > 32768 || word.trim().is_empty() {
                    continue;
                }
                let start = old.len() - old.trim_start().len();
                let new = format!(
                    "{}{}{}",
                    &old[..start],
                    word.trim(),
                    &old[old.trim_end().len()..]
                );
                if old == new || replace(n, &old, &new) {
                    if let Some((old, new)) = saved.saved.remove(&n) {
                        saved.bytes = saved.bytes.saturating_sub(old.len() + new.len());
                    }
                    saved.bytes += old.len() + new.len();
                    saved.saved.insert(n, (old, new));
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{Arrived, Cancel, Command, Navigation, SessionOptions, Update};
    use std::{
        sync::Arc,
        time::{Duration, Instant},
    };

    fn settle(s: &mut PageSession) {
        let start = Instant::now();
        while (s.is_fetching() || s.is_dirty()) && start.elapsed() < Duration::from_secs(5) {
            s.run(Instant::now());
            s.refresh();
        }
    }
    fn eval(s: &mut PageSession, source: &str) -> String {
        s.take_updates();
        s.command(Command::Eval(source.into()), Instant::now());
        s.take_updates()
            .into_iter()
            .find_map(|u| match u {
                Update::Evaluated(r) => Some(r.unwrap()),
                _ => None,
            })
            .unwrap()
    }
    fn fake(batch: &Batch) -> Vec<String> {
        batch.words().map(str::to_uppercase).collect()
    }

    #[test]
    fn translation_prioritizes_view_and_preserves_page_edits() {
        let html = r#"<!doctype html><p style="position:absolute;top:9999px">later</p>
        <a id="link" href="/next"> hello </a><span id="other">change</span>
        <span translate="no">skip</span><code>skip</code><span contenteditable>skip</span>
        <textarea>skip</textarea><i hidden>skip</i><script>
        const a=document.getElementById('link'), t=a.firstChild, b=document.getElementById('other');
        a.onclick=()=>window.hit=7;
        </script>"#;
        let coded: String = html.bytes().map(|b| format!("%{b:02x}")).collect();
        let client = Arc::new(lean_net::Client::new(Default::default()));
        let to = Navigation::to(format!("data:text/html;charset=utf-8,{coded}"));
        let mut arrived = Arrived::fetch(&client, &to, SessionOptions::default()).unwrap();
        let mut s = PageSession::open(&mut arrived, None, None, true, &Cancel::default()).unwrap();
        settle(&mut s);
        let batch = s.translation_batch();
        assert_eq!(batch.words().collect::<Vec<_>>(), ["hello", "change"]);
        let words = fake(&batch);
        eval(&mut s, "b.firstChild.data='edited'");
        s.translate_text(Some((batch, words)));
        assert!(s.is_dirty());
        settle(&mut s);
        assert_eq!(eval(&mut s,"a.onclick();[a.firstChild===t,t.data,a.getAttribute('href'),hit,b.textContent].join('|')"),"true| HELLO |/next|7|edited");
        eval(
            &mut s,
            "document.body.appendChild(document.createTextNode('new'))",
        );
        settle(&mut s);
        let next = s.translation_batch();
        assert_eq!(next.words().collect::<Vec<_>>(), ["edited", "new"]);
        let words = fake(&next);
        s.translate_text(Some((next, words)));
        settle(&mut s);
        let offscreen = s.translation_batch();
        assert_eq!(offscreen.words().collect::<Vec<_>>(), ["later"]);
        let words = fake(&offscreen);
        s.translate_text(Some((offscreen, words)));
        settle(&mut s);
        assert!(s.translation_batch().words().next().is_none());
        eval(&mut s, "b.firstChild.data='newer'");
        s.translate_text(None);
        settle(&mut s);
        assert_eq!(
            eval(
                &mut s,
                "[t.data,b.textContent,document.body.lastChild.data].join('|')"
            ),
            " hello |newer|new"
        );
    }
}
