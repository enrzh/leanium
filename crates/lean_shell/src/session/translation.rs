//! Text only. A round trip grants no right to replace what a script wrote meanwhile.
use super::{MutationRecord, Mutations, PageSession, StyleChange};
use lean_dom::{Document, NodeId};
use lean_style::{Display, Visibility};
use std::collections::{HashMap, HashSet, VecDeque};

/// One outstanding request. Node identities never leave the browser.
#[derive(Default)]
pub struct Batch(Vec<(NodeId, String)>, u64);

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
    generation: u64,
    outstanding: HashSet<NodeId>,
    queue: Option<Candidates>,
    #[cfg(test)]
    scans: usize,
    restoring: bool,
    retry: bool,
}

#[derive(Default)]
struct Candidates {
    scroll: (f32, f32),
    near: VecDeque<NodeId>,
    far: VecDeque<NodeId>,
}

impl Originals {
    pub(super) fn invalidate(&mut self) {
        self.queue = None;
    }

    pub(super) fn retry_restore(&mut self) -> bool {
        self.restoring && std::mem::take(&mut self.retry)
    }

    fn forget(&mut self, n: NodeId) {
        if let Some((old, new)) = self.saved.remove(&n) {
            self.bytes = self.bytes.saturating_sub(old.len() + new.len());
        }
    }

    pub(super) fn observe(&mut self, changes: &Mutations) {
        if changes.is_empty() {
            return;
        }
        self.invalidate();
        self.retry = self.restoring;
        if changes.overflowed {
            // Even the records of freed IDs may be missing.
            self.outstanding.clear();
            self.saved.clear();
            self.bytes = 0;
        } else if !self.saved.is_empty() || !self.outstanding.is_empty() {
            for change in &changes.records {
                if let MutationRecord::Freed { node } = *change {
                    self.forget(node);
                    self.outstanding.remove(&node);
                }
            }
        }
    }

    pub(super) fn memory(&self) -> usize {
        self.bytes
            + (self.outstanding.capacity()
                + self
                    .queue
                    .as_ref()
                    .map_or(0, |q| q.near.capacity() + q.far.capacity()))
                * std::mem::size_of::<NodeId>()
            + self.saved.capacity() * std::mem::size_of::<(NodeId, String, String)>()
    }
}

fn eligible(d: &Document, n: NodeId, restoring: bool) -> bool {
    if !d.is_alive(n) || !d.is_text(n) {
        return false;
    }
    let mut at = n;
    let mut explicit = false;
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
        if !restoring && !explicit {
            if let Some(value) = d.attr_by_name(p, "translate") {
                if value.eq_ignore_ascii_case("no") {
                    return false;
                }
                explicit = value.is_empty() || value.eq_ignore_ascii_case("yes");
            }
        }
        if !restoring
            && (d.attr_by_name(p, "class").is_some_and(|v| {
                v.len() > 8192 || v.split_ascii_whitespace().any(|c| c == "notranslate")
            }) || d.attr_by_name(p, "hidden").is_some())
        {
            return false;
        }
        at = p;
    }
    false
}

fn source(d: &Document, n: NodeId) -> Option<&str> {
    let t = d.text(n)?;
    (t.len() <= 8192
        && !t.contains('\0')
        && t.chars().any(char::is_alphabetic)
        && eligible(d, n, false))
    .then_some(t)
}

impl PageSession<'_> {
    /// Detection needs only a small sample, without building a page-wide box map.
    pub fn language_sample(&self) -> Batch {
        if self.is_frozen() || self.is_design() {
            return Batch::default();
        }
        let v = self.view.borrow();
        self.engine.doc(|d| {
            let mut sample = Batch::default();
            let Some(styles) = &v.styles else {
                return sample;
            };
            let mut bytes = 0;
            for n in d
                .descendants(d.root())
                .take(100_000)
                .filter(|&n| d.is_text(n))
            {
                let Some(t) = source(d, n) else { continue };
                if !d
                    .parent(n)
                    .and_then(|p| styles.get(p))
                    .is_some_and(|s| s.text.visibility == Visibility::Visible)
                    || d.ancestors(n).any(|p| {
                        styles
                            .get(p)
                            .is_some_and(|s| s.layout.display == Display::None)
                    })
                {
                    continue;
                }
                sample.0.push((n, t.to_owned()));
                bytes += t.len();
                if bytes >= 2048 || sample.0.len() == 64 {
                    break;
                }
            }
            sample
        })
    }

    /// Visible blocks first, then the rest in document order. Called on a laid-out page.
    pub fn translation_batch(&mut self) -> Batch {
        if self.is_frozen()
            || self.is_design()
            || self.translations.attempts >= 8192
            || self.translations.bytes >= 4 << 20
        {
            return Batch::default();
        }
        let (x, y) = self.scroll();
        let bottom = y + self.height();
        let v = self.view.borrow();
        let saved = &mut self.translations;
        saved.restoring = false;
        // A request without an answer (e.g. missing packs) must be retryable.
        if !saved.outstanding.is_empty() || saved.queue.as_ref().is_some_and(|q| q.scroll != (x, y))
        {
            saved.invalidate();
            saved.outstanding.clear();
        }
        self.engine.doc(|d| {
            let Some(layout) = &v.layout else {
                return Batch::default();
            };
            if saved.queue.is_none() {
                #[cfg(test)]
                {
                    saved.scans += 1;
                }
                let boxes = layout.text_boxes();
                let right = x + v.viewport().width;
                let mut q = Candidates {
                    scroll: (x, y),
                    ..Default::default()
                };
                for n in d
                    .descendants(d.root())
                    .take(100_000)
                    .filter(|&n| d.is_text(n))
                {
                    let Some(r) = boxes.get(&(n.index() as u32)) else {
                        continue;
                    };
                    let Some(t) = source(d, n) else { continue };
                    if saved.saved.get(&n).is_some_and(|(_, last)| last == t) {
                        continue;
                    }
                    let Some(style) = d.parent(n).and_then(|p| v.styles.as_ref()?.get(p)) else {
                        continue;
                    };
                    if style.layout.display == Display::None
                        || style.text.visibility != Visibility::Visible
                    {
                        continue;
                    }
                    if r.y < bottom && r.y + r.height > y && r.x < right && r.x + r.width > x {
                        q.near.push_back(n);
                    } else {
                        q.far.push_back(n);
                    }
                }
                saved.queue = Some(q);
            }
            let Some(q) = &mut saved.queue else {
                return Batch::default();
            };
            saved.generation = saved.generation.wrapping_add(1);
            let mut batch = Batch(Vec::new(), saved.generation);
            let mut bytes = 0;
            for nodes in [&mut q.near, &mut q.far] {
                while let Some(&n) = nodes.front() {
                    let Some(t) = source(d, n) else {
                        nodes.pop_front();
                        continue;
                    };
                    if batch.0.len() == 64 || bytes + t.len() > 32768 {
                        break;
                    }
                    nodes.pop_front();
                    saved.outstanding.insert(n);
                    batch.0.push((n, t.to_owned()));
                    bytes += t.len();
                }
                if !batch.0.is_empty() {
                    break;
                }
            }
            batch
        })
    }

    /// Reflow through the same text invalidations as a script edit. None restores originals.
    pub fn translate_text(&mut self, answer: Option<(Batch, Vec<String>)>) {
        if self.is_frozen() {
            return;
        }
        if let Some((batch, words)) = &answer {
            if batch.1 != self.translations.generation || batch.0.len() != words.len() {
                return;
            }
        }
        let design = self.is_design();
        if design && answer.is_some() {
            self.translations.invalidate();
            self.translations.outstanding.clear();
            return;
        }
        self.before_edit();
        let saved = &mut self.translations;
        let mut changes = Vec::new();
        self.engine.edit(|d| {
            let Some((batch, words)) = answer else {
                saved.invalidate();
                saved.outstanding.clear();
                saved.attempts = 0;
                saved.bytes = 0;
                let bytes = &mut saved.bytes;
                saved.saved.retain(|&n, (old, new)| {
                    if !d.is_alive(n)
                        || !d.is_text(n)
                        || d.text(n) != Some(new.as_str())
                        || old == new
                    {
                        return false;
                    }
                    if !design && eligible(d, n, true) && d.set_text(n, old).is_ok() {
                        changes.push(StyleChange::Text { node: n });
                        return false;
                    }
                    *bytes += old.len() + new.len();
                    true
                });
                saved.restoring = !saved.saved.is_empty();
                saved.retry = false;
                return;
            };
            for ((n, old), word) in batch.0.into_iter().zip(words) {
                if saved.attempts >= 8192 || saved.bytes >= 4 << 20 {
                    break;
                }
                if !saved.outstanding.remove(&n)
                    || !eligible(d, n, false)
                    || d.text(n) != Some(old.as_str())
                {
                    continue;
                }
                saved.attempts += 1;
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
                if old != new {
                    if d.set_text(n, &new).is_err() {
                        continue;
                    }
                    changes.push(StyleChange::Text { node: n });
                }
                saved.forget(n);
                saved.bytes += old.len() + new.len();
                saved.saved.insert(n, (old, new));
            }
        });
        self.touched_many(changes);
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

    fn page(html: &str) -> PageSession<'static> {
        let coded: String = html.bytes().map(|b| format!("%{b:02x}")).collect();
        let client = Arc::new(lean_net::Client::new(Default::default()));
        let to = Navigation::to(format!("data:text/html;charset=utf-8,{coded}"));
        let arrived = Arrived::fetch(&client, &to, SessionOptions::default()).unwrap();
        let mut s = PageSession::open_whole(arrived, None, None, true, &Cancel::default()).unwrap();
        settle(&mut s);
        s
    }

    #[test]
    fn translation_state_survives_free() {
        let mut s = page("<script>void 0</script><p>bonjour</p>");
        let batch = s.translation_batch();
        let words = fake(&batch);
        let mut s = s.free();
        s.translate_text(Some((batch, words)));
        let mut s = s.free();
        assert_eq!(s.translations.saved.len(), 1);
        s.translate_text(None);
        assert_eq!(eval(&mut s, "document.body.textContent"), "bonjour");
    }

    #[test]
    fn freed_ids_cannot_receive_an_answer_or_an_original() {
        let mut s = page("<script>void 0</script><p>word</p>");
        let batch = s.translation_batch();
        let node = batch.0[0].0;
        let mut changes = Mutations::default();
        changes.records.push(MutationRecord::Freed { node });
        // The reused slot has exactly the same contents.
        s.absorb(changes.clone());
        s.translate_text(Some((batch, vec!["new".into()])));
        assert_eq!(eval(&mut s, "document.body.textContent"), "word");
        let batch = s.translation_batch();
        s.translate_text(Some((batch, vec!["new".into()])));
        s.absorb(changes);
        s.translate_text(None);
        assert_eq!(eval(&mut s, "document.body.textContent"), "new");
        assert_eq!(s.translations.bytes, 0);
    }

    #[test]
    fn design_mode_blocks_sampling_and_late_answers() {
        let mut s = page("<script>void 0</script><p>edit</p>");
        let batch = s.translation_batch();
        eval(&mut s, "document.designMode='on'");
        s.translate_text(Some((batch, vec!["changed".into()])));
        assert_eq!(eval(&mut s, "document.body.textContent"), "edit");
        assert_eq!(s.language_sample().words().count(), 0);
        assert_eq!(s.translation_batch().words().count(), 0);
    }

    #[test]
    fn translation_reports_each_edit_to_incremental_style() {
        let mut s = page("<b>one</b><i>two</i><script>void 0</script>");
        let batch = s.translation_batch();
        let words = fake(&batch);
        s.version(crate::session::Probe::Fresh).unwrap();
        s.translate_text(Some((batch, words)));
        let v = s.view.borrow();
        assert_eq!(
            v.look
                .told()
                .unwrap()
                .iter()
                .filter(|c| matches!(c, StyleChange::Text { .. }))
                .count(),
            2
        );
        assert!(v.style_version.is_none() && v.layout_version.is_none());
    }

    #[test]
    fn translation_reuses_candidates_across_its_own_reflows() {
        let mut s = page(&"<span>word </span>".repeat(150));
        assert_eq!(s.language_sample().words().count(), 64);
        assert!(s.translations.queue.is_none());
        for _ in 0..2 {
            let batch = s.translation_batch();
            assert_eq!(batch.words().count(), 64);
            let words = fake(&batch);
            s.translate_text(Some((batch, words)));
            settle(&mut s);
        }
        assert_eq!(s.translations.scans, 1);
    }

    #[test]
    fn nearest_valid_translate_attribute_wins() {
        let mut s = page(
            r#"<div translate=no>skip<b translate=YES>one</b><i translate="">two</i><em translate=invalid>skip</em></div>"#,
        );
        assert_eq!(
            s.translation_batch().words().collect::<Vec<_>>(),
            ["one", "two"]
        );
    }

    #[test]
    fn detached_original_is_restored_on_return() {
        let mut s = page("<p>word</p><script>const item=document.querySelector('p')</script>");
        let batch = s.translation_batch();
        s.translate_text(Some((batch, vec!["new".into()])));
        eval(&mut s, "item.remove()");
        s.translate_text(None);
        assert_eq!(s.translations.bytes, 7);
        eval(&mut s, "document.body.appendChild(item)");
        settle(&mut s);
        assert_eq!(eval(&mut s, "item.textContent"), "word");
        assert_eq!(s.translations.bytes, 0);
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
        let mut s = page(html);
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
