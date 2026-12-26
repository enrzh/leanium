//! The words of the field that the user has just edited, for the spell checker of the
//! system. It belongs to the browser: this session says which words there are and where
//! they are seen, all of those around the caret, and never learns which are wrong. So
//! neither script nor what a page process may have been made to do can find out what the user has in his
//! dictionary, and no time that script can measure depends on it.
//!
//! Only the field with the focus is looked at, only after the user has typed in it, and
//! only when he pauses. Passwords, addresses and what says `spellcheck=false` are left
//! alone, as is everything in a frame. What was a password once stays one.
//! SEAM: text in a frame is not checked.

use lean_ipc::access::{Word, Words, MAX_CHECKED, MAX_WORDS};
use lean_layout::TextPosition;
use lean_paint::FontContext;

use super::*;
use crate::shadow::walk_shown;

/// How much of an element with `contenteditable` is looked at to find the caret there.
const MAX_HOST: usize = 32 << 10;
/// The user has stopped typing.
const PAUSE: Duration = Duration::from_millis(400);
/// The page has changed around the field.
const REST: Duration = Duration::from_millis(200);

#[derive(Default)]
pub(in crate::session) struct Spelling {
    /// The browser has a checker.
    on: bool,
    /// The field that the user has typed in.
    field: Option<NodeId>,
    /// When its words are looked for.
    due: Option<Instant>,
    /// What was told and holds, and the layout it was last found in.
    told: Option<(u64, Words)>,
}

/// Whether the text of a field may be checked.
fn may_check(d: &Document, node: NodeId) -> bool {
    let plain = match forms::input_type(d, node) {
        Some(kind) => kind == "text" || kind == "search",
        None => forms::takes_text(d, node),
    };
    // What is for a login or a card is no text either, also while the page shows it.
    let secret = d.attr_by_name(node, "autocomplete").is_some_and(|v| {
        v.split_ascii_whitespace().map(str::to_ascii_lowercase).any(|w| {
            matches!(w.as_str(), "username" | "email" | "url" | "new-password" | "current-password" | "one-time-code") || w.starts_with("cc-")
        })
    });
    let says = |n: NodeId| match d.attr_by_name(n, "spellcheck") {
        Some(v) if v.eq_ignore_ascii_case("false") => Some(false),
        Some(v) if v.is_empty() || v.eq_ignore_ascii_case("true") => Some(true),
        _ => None,
    };
    plain && !secret && !d.holds_password(node) && std::iter::once(node).chain(d.ancestors(node)).find_map(says) != Some(false)
}

/// The words of a text as the bytes they go from and to.
fn words(text: &str) -> Vec<(usize, usize)> {
    let inside = |c: char| c.is_alphanumeric() || matches!(c, '\'' | '\u{2019}' | '\u{ad}' | '\u{300}'..='\u{36f}');
    let mut out = Vec::new();
    let mut start = None;
    for (i, c) in text.char_indices().chain([(text.len(), ' ')]) {
        match (inside(c), start) {
            (true, None) => start = Some(i),
            (false, Some(from)) => {
                start = None;
                let quotes = |c: char| c == '\'' || c == '\u{2019}';
                let word = &text[from..i];
                let first = from + word.len() - word.trim_start_matches(quotes).len();
                let last = first + text[first..i].trim_end_matches(quotes).len();
                if text[first..last].chars().any(char::is_alphabetic) {
                    out.push((first, last));
                }
            }
            _ => {}
        }
    }
    out
}

/// The part of a text around the caret that is checked: whole words, unless one is as long
/// as that itself.
fn around(text: &str, caret: usize) -> std::ops::Range<usize> {
    if text.len() <= MAX_CHECKED {
        return 0..text.len();
    }
    let from = caret.min(text.len()).saturating_sub(MAX_CHECKED / 2).min(text.len() - MAX_CHECKED);
    let (first, last) = (text.ceil_char_boundary(from), text.floor_char_boundary(from + MAX_CHECKED));
    let part = &text[first..last];
    let gap = |c: char| c.is_whitespace();
    let start = if first == 0 { 0 } else { part.find(gap).unwrap_or(0) };
    let end = if last == text.len() { part.len() } else { part.rfind(gap).unwrap_or(part.len()) };
    if start < end { first + start..first + end } else { first..last }
}

/// The part of `r` that is in `within`, if that is any.
fn seen(r: &Rect, within: &Rect) -> Option<[f32; 4]> {
    let (left, top) = (r.x.max(within.x), r.y.max(within.y));
    let (right, bottom) = (r.right().min(within.right()), r.bottom().min(within.bottom()));
    (right - left > 0.5 && bottom - top > 0.5).then_some([left, top, right - left, bottom - top])
}

impl PageSession<'_> {
    /// The browser checks words, or does not.
    pub(in crate::session) fn spell(&mut self, on: bool) {
        self.forget_words();
        self.input.spelling = Spelling { on, ..Spelling::default() };
    }

    /// What was told does not hold any more.
    fn forget_words(&mut self) {
        if self.input.spelling.told.take().is_some() {
            self.updates.push(Update::Words(None));
        }
    }

    /// The user has changed the field with the focus.
    pub(super) fn words_typed(&mut self) {
        if !self.input.spelling.on || self.is_framed() {
            return;
        }
        self.forget_words();
        let field = self.input.focus.filter(|&n| self.engine.doc(|d| may_check(d, n)));
        let secret = self.input.edit.as_ref().is_some_and(|e| e.kind == TextKind::Password);
        self.input.spelling.field = field.filter(|_| !secret);
        self.input.spelling.due = self.input.spelling.field.map(|_| Instant::now() + PAUSE);
    }

    /// The user has pressed a key in something that script edits.
    pub(super) fn key_typed(&mut self, key: &Key) {
        if self.input.spelling.on && self.input.edit.is_none() && matches!(key, Key::Text(_) | Key::Enter | Key::Backspace | Key::Delete) {
            self.words_typed();
        }
    }

    /// When words are to be looked for.
    pub(in crate::session) fn words_at(&self) -> Option<Instant> {
        self.input.spelling.due.filter(|_| self.visible)
    }

    /// Before the browser gets the updates: tells it the words, or that they are gone.
    pub(in crate::session) fn follow_words(&mut self) {
        let s = &self.input.spelling;
        if !s.on || s.field.is_none() {
            return;
        }
        if s.field != self.input.focus || self.frozen {
            self.forget_words();
            (self.input.spelling.field, self.input.spelling.due) = (None, None);
            return;
        }
        let (now, generation) = (Instant::now(), self.generation());
        // The words may be elsewhere soon. Until then they stay, or on a page that always
        // moves something they would come and go.
        if s.told.as_ref().is_some_and(|told| told.0 != generation) {
            self.input.spelling.due.get_or_insert(now + REST);
        }
        if self.input.spelling.due.is_none_or(|due| due > now) {
            return;
        }
        if self.input.composing.is_some() || self.host_composes() {
            self.input.spelling.due = Some(now + PAUSE);
            return;
        }
        self.input.spelling.due = None;
        // Script may have changed what it is.
        let field = self.input.spelling.field.filter(|&n| self.engine.doc(|d| connected(d, n) && may_check(d, n)));
        let Some(field) = field else { return self.forget_words() };
        let found = if self.input.edit.is_some() { self.words_in_field() } else { self.words_in_host(field) };
        let Some(found) = found else { return self.forget_words() };
        if self.input.spelling.told.as_ref().is_none_or(|told| told.1 != found) {
            self.updates.push(Update::Words(Some(Box::new(found.clone()))));
        }
        self.input.spelling.told = Some((generation, found));
    }

    fn words_in_field(&mut self) -> Option<Words> {
        self.sync_edit();
        let (stops, content) = self.stops()?;
        let e = self.input.edit.as_ref().filter(|e| e.kind != TextKind::Password)?;
        let fixed = self.rect_of(e.node)?.1;
        let whole = e.text.text();
        let part = around(whole, e.text.caret());
        let text = &whole[part.clone()];
        let within = |x: f32| x.clamp(content.x - 1.0, content.right());
        let last = stops.len().checked_sub(1)?;
        let (mut at, mut count) = (0, whole[..part.start].chars().count());
        let mut out = Vec::new();
        for (from, to) in words(text) {
            count += text[at..from].chars().count();
            let start = count;
            count += text[from..to].chars().count();
            at = to;
            let areas: Vec<_> = lines(&stops, start.min(last), count.min(last), within).iter().filter_map(|r| seen(r, &content)).collect();
            if !areas.is_empty() && out.len() < MAX_WORDS {
                out.push(Word { from: from as u32, to: to as u32, areas });
            }
        }
        Some(Words { text: text.to_owned(), words: out, fixed })
    }

    /// The words in an element with `contenteditable`.
    fn words_in_host(&mut self, host: NodeId) -> Option<Words> {
        let (area, fixed) = self.rect_of(host)?;
        let caret = self.host_text_caret().or(self.input.selection.map(|s| s.to));
        let v = &mut *self.view.borrow_mut();
        let fonts = v.fonts.get_or_insert_with(FontContext::new);
        let (layout, styles) = (v.layout.as_ref()?, v.styles.as_ref()?);
        // SEAM: in one that is scrolled itself, or within something else, the places would
        // be wrong, so nothing is marked.
        let scrolled = self.engine.doc(|d| crate::places::shift(d, styles, &v.scrolls, host).0);
        if scrolled != (0.0, 0.0) || v.scrolls.get(&host).is_some_and(|p| p.x != 0.0 || p.y != 0.0) {
            return None;
        }
        self.engine.doc(|d| {
            let mut text = String::new();
            // Where each node begins in it.
            let mut parts: Vec<(usize, NodeId)> = Vec::new();
            walk_shown(d, host, |n| {
                if text.len() >= MAX_HOST {
                    return false;
                }
                if let Some(t) = d.text(n).filter(|_| d.is_text(n)) {
                    parts.push((text.len(), n));
                    text.push_str(t);
                    return true;
                }
                let Some(style) = styles.get(n) else { return false };
                let off = n != host && d.attr_by_name(n, "spellcheck").is_some_and(|v| v.eq_ignore_ascii_case("false"));
                if off || style.layout.display == Display::None {
                    return false;
                }
                if style.layout.display != Display::Inline || d.tag(n) == Some(a::BR) {
                    text.push('\n');
                }
                true
            });
            text.truncate(text.floor_char_boundary(MAX_HOST));
            // SEAM: the caret of a script that draws its own is not known; then it is the start.
            let caret = caret.and_then(|c| parts.iter().find(|p| p.1 == c.node).map(|p| p.0 + c.offset));
            let part = around(&text, caret.unwrap_or(0));
            let first = part.start;
            // A place in the part.
            let place = |at: usize| {
                let at = first + at;
                let (start, node) = *parts.get(parts.partition_point(|p| p.0 <= at).checked_sub(1)?)?;
                Some(TextPosition { node, offset: at - start })
            };
            let all: Vec<_> = words(&text[part.clone()]).into_iter().take(MAX_WORDS).filter_map(|(from, to)| {
                // Its end is behind its last letter, not at the start of the next node.
                let mut end = place(to - 1)?;
                end.offset += 1;
                Some(((from, to), (place(from)?, end)))
            }).collect();
            let pieces: Vec<_> = all.iter().map(|w| w.1).collect();
            let rects = layout.text_rects(d, fonts, &pieces, None);
            let found = all.iter().zip(rects).filter_map(|(((from, to), _), rects)| {
                let areas: Vec<_> = rects.iter().filter_map(|r| seen(r, &area)).collect();
                (!areas.is_empty()).then_some(Word { from: *from as u32, to: *to as u32, areas })
            });
            Some(Words { words: found.collect(), fixed, text: text[part].to_owned() })
        })
    }

    /// The user has chosen another word for the one at the caret, or for what is selected.
    pub(in crate::session) fn respell(&mut self, word: &str) {
        self.sync_edit();
        if self.host_now().is_some() {
            self.mirror_host();
            let part = match self.host_text_caret() {
                Some(at) if self.selection().is_none() => {
                    let found = self.engine.doc(|d| words(d.text(at.node)?).into_iter().find(|w| w.0 <= at.offset && at.offset <= w.1));
                    let Some((from, to)) = found else { return };
                    Some((TextPosition { node: at.node, offset: from }, TextPosition { node: at.node, offset: to }))
                }
                _ => None,
            };
            return self.replace_in_host(part, word);
        }
        let Some(e) = &self.input.edit else { return };
        if e.text.selection().is_empty() {
            let caret = e.text.caret();
            let Some((from, to)) = words(e.text.text()).into_iter().find(|w| w.0 <= caret && caret <= w.1) else { return };
            self.edit_caret(|t| t.select(from, to));
        }
        self.change_text("insertReplacementText", Some(word), |t| t.insert(word));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_of_a_text() {
        let text = "Don't 'quote' \u{e4}b-cd, 12 3rd \u{2019}";
        let all: Vec<&str> = words(text).into_iter().map(|(from, to)| &text[from..to]).collect();
        assert_eq!(all, ["Don't", "quote", "\u{e4}b", "cd", "3rd"]);
        assert!(words("").is_empty());
    }

    #[test]
    fn only_what_is_around_the_caret_is_checked() {
        assert_eq!(around("a b", 9), 0..3);
        let text = "\u{e4}bc ".repeat(4000);
        for caret in [0, 7, 9000, text.len(), usize::MAX] {
            let part = around(&text, caret);
            assert!(part.len() <= MAX_CHECKED && part.len() > MAX_CHECKED - 20);
            assert!(part.start <= caret && (part.end >= caret.min(text.len())));
            let part = &text[part];
            assert!(words(part).iter().all(|w| &part[w.0..w.1] == "\u{e4}bc"));
        }
        // One word.
        let text = "\u{e4}".repeat(9000);
        assert!(around(&text, 9001).len() <= MAX_CHECKED);
        assert!(!text[around(&text, 9001)].is_empty());
        let text = format!("{} {}", "a".repeat(9000), "b".repeat(9000));
        assert!(!text[around(&text, 9000)].is_empty());
    }

    #[test]
    fn which_fields_are_checked() {
        let is = |html: &str| {
            let doc = lean_dom::parse_html(format!("<body>{html}").as_bytes(), None);
            let node = doc.descendants(doc.root()).find(|&n| doc.attr_by_name(n, "id") == Some("x")).unwrap();
            may_check(&doc, node)
        };
        for yes in ["<textarea id=x>", "<input id=x>", "<input id=x type=search>", "<div id=x contenteditable>", "<p spellcheck=false><input id=x spellcheck>"] {
            assert!(is(yes), "{yes}");
        }
        for no in [
            "<input id=x type=password>", "<input id=x type=email>", "<input id=x type=url>", "<input id=x type=number>", "<div id=x>",
            "<textarea id=x spellcheck=false>", "<div spellcheck=false><div id=x contenteditable>", "<input id=x autocomplete='section-a cc-number'>",
            "<input id=x autocomplete=current-password>",
        ] {
            assert!(!is(no), "{no}");
        }
    }
}
