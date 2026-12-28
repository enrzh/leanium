//! Inline formatting contexts: line breaking, vertical and horizontal
//! alignment (CSS 2.2 sections 9.4.2 and 10.8, CSS Text 3).
//!
//! The text of the whole context is measured once into prefix sums, so the
//! width of any range costs one subtraction. Lines are then filled greedily
//! between break opportunities.

mod dictionary;

use lean_paint::visual_order;
use lean_style::{
    BaselineSource, BorderStyle, BoxDecorationBreak, Clear, Color, ComputedStyle, Continue,
    Direction, Hyphens, LengthOrAuto, LineBreak, OverflowWrap, Position, TextAlign, TextAlignLast,
    TextBoxTrim, TextJustify, TextOverflow, TextWrapStyle, ThinStr, UnicodeBidi, VerticalAlign,
    WhiteSpace, WordBreak,
};

use crate::boxes::*;
use crate::engine::{finite, Cb, Engine, Lined};
use crate::flow::Flow;
use crate::strays::{self, Stray};
use crate::text::FontInfo;
use crate::turn::{Letters, Turn};

const SHY: &str = "\u{AD}";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Is {
    Text,
    Break,
    Atom,
    Open,
    Close,
    Float,
    Abs,
}

/// A piece of inline content in document order.
#[derive(Clone, Copy, Debug)]
struct Item {
    is: Is,
    level: u8,
    /// No wrapping inside the text.
    nowrap: bool,
    /// No wrapping between this and the previous content.
    nowrap_before: bool,
    /// Quirks mode: a picture that text without a space sticks to.
    glued: bool,
    /// Text: may break between any two characters; `Some(true)` always,
    /// `Some(false)` only if a word does not fit on a line.
    break_any: Option<bool>,
    id: u32,
    /// Offset in the context's text.
    off: u32,
    /// Bytes of text; for atoms the index in `Scratch::atoms`.
    len: u32,
    /// Width of an edge; for atoms the margin box.
    w: f32,
}

#[derive(Clone, Copy, Debug, Default)]
struct Atom {
    w: f32,
    min_w: f32,
    h: f32,
    /// Baseline below the top of the margin box.
    base: f32,
    left: f32,
    top: f32,
}

/// Rounding when content is compared with the room for it.
const EPS: f32 = 0.05;

/// Extra width at an offset, from edges of inline boxes.
#[derive(Clone, Copy, Debug)]
struct Extra {
    off: u32,
    w: f32,
    /// How much narrower the content can get.
    give: f32,
    close: bool,
}

/// An open inline box while a line is assembled.
#[derive(Clone, Copy, Debug)]
struct Open {
    id: u32,
    style: u32,
    font: FontInfo,
    /// Baseline below the line's (or the group's) baseline.
    shift: f32,
    group: u16,
    /// Accumulated relative positioning.
    dx: f32,
    dy: f32,
    entry: u32,
    /// The line has content inside of it.
    filled: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Part {
    Text,
    Space,
    /// Margin, border and padding at one end of an inline box.
    Edge,
    Atom,
    Box,
    Abs,
    Skip,
}

/// In `Entry::b` of a box: it begins on this line. Once the line is in visual
/// order: its left edge is here.
const STARTS: u32 = 2;
/// In `Entry::b` of a box: it ends on this line, or its right edge is here.
const ENDS: u32 = 1;

/// Something placed on the current line.
#[derive(Clone, Copy, Debug)]
struct Entry {
    part: Part,
    level: u8,
    ellipsis: Dots,
    hyphen: bool,
    /// Box: first line of the box.
    fresh: bool,
    group: u16,
    id: u32,
    /// Text range. For boxes the entry after their last one, and [`STARTS`]
    /// and [`ENDS`].
    a: u32,
    b: u32,
    x: f32,
    w: f32,
    y: f32,
    h: f32,
    dx: f32,
    dy: f32,
    extra: f32,
}

/// Boxes with `vertical-align: top | bottom` and what is inside them.
#[derive(Clone, Copy, Debug)]
struct Group {
    top: f32,
    bottom: f32,
    at_bottom: bool,
    /// Something is in it. A box without height at 0 counts, too.
    filled: bool,
}

/// An end of a box whose edges are on all of its lines.
struct Around {
    off: u32,
    close: bool,
    /// The left and right edges of all that are open after it, or the other
    /// way round from right to left.
    edges: (f32, f32),
}

/// Reused buffers.
#[derive(Default)]
pub struct Scratch {
    items: Vec<Item>,
    atoms: Vec<Atom>,
    extras: Vec<Extra>,
    /// Offset and whether the break is forced.
    breaks: Vec<(u32, bool)>,
    /// See `breaks.rs`.
    simple: Vec<u32>,
    /// `sums[i]` is the width of the text before byte `i`.
    sums: Vec<f64>,
    entries: Vec<Entry>,
    open: Vec<Open>,
    groups: Vec<Group>,
    /// Text whose font needs its own room above and below the baseline.
    tall: Vec<Stray>,
    lines: Vec<Line>,
    frags: Vec<Frag>,
    bidi: bool,
    /// The direction of the block, or that of the line with `paragraphs`.
    rtl: bool,
    /// With `unicode-bidi: plaintext`, where each begins and whether it goes to
    /// the left.
    paragraphs: Vec<(u32, bool)>,
    /// The text has soft hyphens.
    soft: bool,
    automatic: Vec<u32>,
    /// There may be tabs in the text.
    tabs: bool,
    /// Spaces at the end of a line may take room.
    keeps: bool,
    /// Where boxes with `box-decoration-break: clone` start and end. Their
    /// edges are on each of their lines.
    clones: Vec<Around>,
    /// Next item to put on a line.
    next: usize,
    /// The text has the styles of the first line, see `leads.rs`.
    lead: bool,
    /// What `text-box-trim` cuts off below the last line so far.
    trimmed: f32,
    /// How many of the spaces at the end of a line show depends on its room.
    hung: bool,
}

impl Scratch {
    fn clear(&mut self) {
        self.items.clear();
        self.atoms.clear();
        self.extras.clear();
        self.clones.clear();
        self.breaks.clear();
        self.automatic.clear();
        self.sums.clear();
        self.entries.clear();
        self.open.clear();
        self.groups.clear();
        self.tall.clear();
        self.lines.clear();
        self.frags.clear();
        self.bidi = false;
        self.rtl = false;
        self.paragraphs.clear();
        self.tabs = false;
        self.keeps = false;
        self.next = 0;
    }

    /// Takes what was gathered from another one.
    fn swap_content(&mut self, o: &mut Scratch) {
        std::mem::swap(&mut self.items, &mut o.items);
        std::mem::swap(&mut self.atoms, &mut o.atoms);
        std::mem::swap(&mut self.extras, &mut o.extras);
        std::mem::swap(&mut self.clones, &mut o.clones);
        std::mem::swap(&mut self.soft, &mut o.soft);
        std::mem::swap(&mut self.automatic, &mut o.automatic);
        std::mem::swap(&mut self.breaks, &mut o.breaks);
        std::mem::swap(&mut self.sums, &mut o.sums);
        std::mem::swap(&mut self.tall, &mut o.tall);
        (self.lead, self.tabs, self.keeps) = (o.lead, o.tabs, o.keeps);
    }

    /// Whether text in `p..q` may be cut between any two characters.
    fn breaks_anywhere(&self, p: u32, q: u32) -> bool {
        let i = self.items.partition_point(|k| k.off < q);
        for k in self.items[..i].iter().rev().filter(|k| k.is == Is::Text) {
            if k.off + k.len > p && k.break_any == Some(true) {
                return true;
            }
            if k.off < p {
                break;
            }
        }
        false
    }

    /// Whether the text can be cut at `b` in an emergency; with `Some(true)`
    /// only where that counts for the smallest width.
    fn cuts(&self, b: u32, like: Option<bool>) -> bool {
        let ok = |k: &Item| k.is == Is::Text && k.break_any.is_some() && k.break_any >= like;
        let at = |b: u32| {
            let i = self.items.partition_point(|k| k.off <= b);
            let content = |k: &&Item| matches!(k.is, Is::Text | Is::Atom | Is::Break);
            self.items[..i].iter().rev().find(content).is_some_and(ok)
        };
        b > 0 && at(b - 1) && at(b)
    }

    /// The edges that a line ending at `q` has at its end, and the next one at
    /// its start, because of boxes that go on.
    #[inline]
    fn cloned(&self, q: u32) -> (f32, f32) {
        if self.clones.is_empty() {
            return (0.0, 0.0);
        }
        // Boxes that end here belong to the line before, others to the next.
        let mut i = self.clones.partition_point(|c| c.off < q);
        while self.clones.get(i).is_some_and(|c| c.off == q && c.close) {
            i += 1;
        }
        let (start, end) = i
            .checked_sub(1)
            .map_or((0.0, 0.0), |i| self.clones[i].edges);
        (end, start)
    }

    fn clone_edge(&mut self, off: u32, close: bool, (start, end): (f32, f32)) {
        let (a, b) = self.clones.last().map_or((0.0, 0.0), |c| c.edges);
        let edges = (a + start, b + end);
        self.clones.push(Around { off, close, edges });
    }

    fn width(&self, a: u32, b: u32) -> f32 {
        (self.sums[b as usize] - self.sums[a as usize]) as f32
    }
}

/// How a line ends.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum End {
    Soft,
    Forced,
    Last,
    /// More lines follow but are cut off (`-webkit-line-clamp`). Says whether
    /// the next would be of the same paragraph.
    Clamped(bool),
}

struct Lines {
    id: u32,
    px: f32,
    cx: f32,
    cw: f32,
    top: f32,
    root: Open,
    align: TextAlign,
    /// The same for lines at the end of a paragraph.
    align_last: TextAlign,
    ellipsis: bool,
    /// What stands for it.
    dots: Option<ThinStr>,
    quirks: bool,
}

fn may_need_bidi(text: &str) -> bool {
    !text.is_ascii()
        && text.chars().any(|c| {
            matches!(c as u32,
                0x590..=0x8FF | 0x200F | 0x202A..=0x202E | 0x2066..=0x2069
                | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF | 0x10800..=0x10FFF | 0x1E800..=0x1EFFF)
        })
}

/// The levels of a text with control characters added at some offsets.
fn marked_levels(text: &str, marks: &[(u32, char)], base: unicode_bidi::Level) -> Vec<u8> {
    let mut marked = String::with_capacity(text.len() + marks.len() * 3);
    // Whether a byte is one of `text`.
    let mut own = Vec::with_capacity(marked.capacity());
    let mut at = 0;
    for (off, c) in marks {
        let off = (*off as usize).min(text.len());
        if let Some(part) = text.get(at..off) {
            marked.push_str(part);
            own.resize(marked.len(), true);
            at = off;
        }
        marked.push(*c);
        own.resize(marked.len(), false);
    }
    marked.push_str(text.get(at..).unwrap_or(""));
    own.resize(marked.len(), true);
    let info = unicode_bidi::BidiInfo::new(&marked, Some(base));
    let levels = info.levels.iter().zip(own);
    levels.filter(|l| l.1).map(|l| l.0.number()).collect()
}

/// The levels of a text whose paragraphs have a direction each, from their
/// first letter that has one, and those in `paragraphs`.
#[cold]
fn plain_levels(
    text: &str,
    marks: &[(u32, char)],
    rtl: bool,
    paragraphs: &mut Vec<(u32, bool)>,
) -> Vec<u8> {
    let mut levels = Vec::with_capacity(text.len());
    let mut marks = marks;
    let mut at = 0;
    for part in text.split_inclusive('\n') {
        let rtl = match unicode_bidi::get_base_direction(part) {
            unicode_bidi::Direction::Ltr => false,
            unicode_bidi::Direction::Rtl => true,
            unicode_bidi::Direction::Mixed => rtl,
        };
        paragraphs.push((at, rtl));
        let level = match rtl {
            true => unicode_bidi::Level::rtl(),
            false => unicode_bidi::Level::ltr(),
        };
        let end = at + part.len() as u32;
        let last = end as usize >= text.len();
        let own = marks.partition_point(|m| m.0 < end || last);
        let (here, rest) = marks.split_at(own);
        let here: Vec<_> = here.iter().map(|m| (m.0 - at, m.1)).collect();
        levels.extend(marked_levels(part, &here, level));
        (at, marks) = (end, rest);
    }
    levels
}

/// The control characters that do what `unicode-bidi` asks for, at the start
/// and the end of a box.
fn controls(st: &ComputedStyle) -> (&'static [char], &'static [char]) {
    let rtl = st.text.direction == Direction::Rtl;
    match st.rare.unicode_bidi {
        UnicodeBidi::Normal => (&[], &[]),
        UnicodeBidi::Embed if rtl => (&['\u{202B}'], &['\u{202C}']),
        UnicodeBidi::Embed => (&['\u{202A}'], &['\u{202C}']),
        UnicodeBidi::Isolate if rtl => (&['\u{2067}'], &['\u{2069}']),
        UnicodeBidi::Isolate => (&['\u{2066}'], &['\u{2069}']),
        UnicodeBidi::BidiOverride if rtl => (&['\u{202E}'], &['\u{202C}']),
        UnicodeBidi::BidiOverride => (&['\u{202D}'], &['\u{202C}']),
        UnicodeBidi::IsolateOverride if rtl => {
            (&['\u{2068}', '\u{202E}'], &['\u{202C}', '\u{2069}'])
        }
        UnicodeBidi::IsolateOverride => (&['\u{2068}', '\u{202D}'], &['\u{202C}', '\u{2069}']),
        UnicodeBidi::Plaintext => (&['\u{2068}'], &['\u{2069}']),
    }
}

fn nowrap(ws: WhiteSpace) -> bool {
    matches!(ws, WhiteSpace::Nowrap | WhiteSpace::Pre)
}

impl Engine<'_> {
    /// The style of a box on a line, which on the first one may be another.
    #[inline(always)]
    fn style_on(&self, id: u32, lead: bool) -> u32 {
        match lead {
            true => self.t.lead_style(id),
            false => self.t.b(id).style,
        }
    }

    /// Control characters for the inline boxes with `unicode-bidi`, by offset
    /// in the text.
    fn direction_marks(&self, id: u32) -> Vec<(u32, char)> {
        let mut out = Vec::new();
        let mut add = |off: u32, chars: &[char]| out.extend(chars.iter().map(|c| (off, *c)));
        let own = match self.st(id).rare.unicode_bidi {
            // Blocks are isolated anyway.
            UnicodeBidi::BidiOverride | UnicodeBidi::IsolateOverride => controls(self.st(id)),
            _ => (&[][..], &[][..]),
        };
        add(0, own.0);
        let (mut off, mut parent, mut at) = (0, id, self.t.b(id).first);
        loop {
            if at == NONE {
                if parent == id {
                    break;
                }
                add(off, controls(self.st(parent)).1);
                (at, parent) = (self.t.b(parent).next, self.t.b(parent).parent);
                continue;
            }
            let k = self.t.b(at);
            match k.kind {
                _ if k.has(ABS | FLOAT) => {}
                Kind::Inline => {
                    add(off, controls(self.st(at)).0);
                    (parent, at) = (at, k.first);
                    continue;
                }
                Kind::Text => off += k.aux,
                Kind::Break => off += 1,
                _ => off += 3,
            }
            at = k.next;
        }
        add(off, own.1);
        out
    }

    /// How the text in a control ends where that does: what was typed as the
    /// control says, which is not at all while it has the focus (see
    /// `ua.css`), so that it scrolls to the caret. A `::placeholder` has a say
    /// of its own, and is cut only in a control for one line.
    fn control_cut(&self, control: u32) -> &TextOverflow {
        let own = match self.t.b(control).has(CLIP) {
            true => &self.st(control).rare.text_overflow,
            false => &TextOverflow::Clip,
        };
        let Some(c) = self.t.controls.get(self.t.b(control).aux as usize) else { return own };
        match self.styles.get(c.hint as usize).filter(|_| c.hint != NONE) {
            None => own,
            Some(_) if c.kind != ControlKind::Text => &TextOverflow::Clip,
            Some(hint) => match &hint.rare.text_overflow {
                TextOverflow::Clip => &self.st(control).rare.text_overflow,
                says => says,
            },
        }
    }

    /// Whether each paragraph in a block has a direction of its own. What is
    /// inside of a control or beside blocks has no style for that itself.
    fn is_plaintext(&self, id: u32) -> bool {
        let mut id = id;
        while self.t.b(id).node == 0 && self.t.b(id).parent != NONE {
            id = self.t.b(id).parent;
        }
        self.st(id).rare.unicode_bidi == UnicodeBidi::Plaintext
    }

    /// Whether the text before `q` ends with a soft hyphen, which shows when
    /// the line ends there, and the width of the hyphen.
    fn hyphen(&mut self, s: &Scratch, base: u32, q: u32) -> f32 {
        let text = &self.t.text.as_bytes()[base as usize..];
        if !s.soft
            || (s.automatic.binary_search(&q).is_err()
                && (q < 2 || text.get(q as usize - 2..q as usize) != Some(SHY.as_bytes())))
        {
            return 0.0;
        }
        let i = s.items.partition_point(|k| k.off < q);
        let text = s.items[..i].iter().rev().find(|k| k.is == Is::Text);
        let Some(id) = text.map(|k| k.id) else {
            return 0.0;
        };
        let st = self.st(id);
        if st.text.hyphens == Hyphens::None {
            return 0.0;
        }
        let style = self.style_on(id, s.lead);
        let info = self.texts.index(style, self.styles, self.fonts);
        let key = (self.t.b(id).style, info);
        if let Some(&width) = self.hyphen_widths.get(&key) {
            return width;
        }
        let hyphen = st.fine().hyphenate_character.clone();
        let hyphen = hyphen.as_deref().unwrap_or("-");
        let runs = self.texts.shape(info, false, hyphen, self.fonts);
        let width = runs.iter().map(|r| r.advance).sum();
        if self.hyphen_widths.len() < 4096 {
            self.hyphen_widths.insert(key, width);
        }
        width
    }

    /// Collects the content of a block container and measures it. Without
    /// `cb` the content is only prepared for intrinsic sizes.
    fn gather(&mut self, id: u32, s: &mut Scratch, cb: Option<Cb>, full: bool) {
        s.clear();
        let b = *self.t.b(id);
        let Some(ifc) = self.t.ifcs.get(b.aux as usize).copied() else {
            return;
        };
        let base = ifc.text as usize;
        let range = base..base + ifc.text_len as usize;
        s.rtl = self.st(id).text.direction == Direction::Rtl;
        let text = self.t.text.get(range.clone()).unwrap_or("");
        let marks = self.direction_marks(id);
        s.bidi = s.rtl || !marks.is_empty() || may_need_bidi(text);
        s.soft = !text.is_ascii() && text.contains(SHY);
        let levels = if s.bidi {
            let level = match s.rtl {
                true => unicode_bidi::Level::rtl(),
                false => unicode_bidi::Level::ltr(),
            };
            if self.is_plaintext(id) {
                plain_levels(text, &marks, s.rtl, &mut s.paragraphs)
            } else if marks.is_empty() {
                let info = unicode_bidi::BidiInfo::new(text, Some(level));
                info.levels.iter().map(|l| l.number()).collect()
            } else {
                marked_levels(text, &marks, level)
            }
        } else {
            Vec::new()
        };
        let base_level = u8::from(s.rtl);
        let level = |off: u32| levels.get(off as usize).copied().unwrap_or(base_level);

        s.sums.push(0.0);
        let basis = cb.map_or(0.0, |c| c.w);
        let mut off = 0u32;
        let mut parent = id;
        // The outermost box passed since the last content.
        let mut around = id;
        let mut any_break = false;
        let mut budget = 2048;
        let mut at = b.first;
        // Quirks mode: pictures in cells without a width stay with their text
        // when the cell looks for its smallest width.
        let sticky = cb.is_none() && self.full_quirks && {
            let up = self.t.b(b.parent.min(self.t.boxes.len() as u32 - 1));
            let cell = match b.kind {
                Kind::Cell => Some(b.style),
                _ if b.node == 0 && up.kind == Kind::Cell => Some(up.style),
                _ => None,
            };
            cell.is_some_and(|s| crate::sized::is_auto(&self.styles[s as usize].layout.width))
        };
        // Where the current line of preformatted text starts, for tabs.
        let mut line_at = -f64::from(finite(self.st(id).text.text_indent.resolve(basis)));
        let lead = s.lead;
        loop {
            if at == NONE {
                if parent == id {
                    break;
                }
                let p = *self.t.b(parent);
                let w = if p.has(NO_END) && !self.clones(parent) {
                    0.0
                } else {
                    self.edge(parent, basis, self.is_rtl(parent))
                };
                s.items.push(Item {
                    is: Is::Close,
                    level: level(off.saturating_sub(1)),
                    nowrap: false,
                    nowrap_before: false,
                    glued: false,
                    break_any: None,
                    id: parent,
                    off,
                    len: 0,
                    w,
                });
                if w != 0.0 {
                    s.extras.push(Extra {
                        off,
                        w,
                        give: 0.0,
                        close: true,
                    });
                }
                if self.clones(parent) {
                    let (start, end) = self.both_edges(parent, basis);
                    s.clone_edge(off, true, (-start, -end));
                }
                at = p.next;
                if around == parent {
                    around = p.parent;
                }
                parent = p.parent;
                continue;
            }
            let k = *self.t.b(at);
            let mut item = Item {
                is: Is::Text,
                level: level(off),
                nowrap: false,
                nowrap_before: false,
                glued: false,
                break_any: None,
                id: at,
                off,
                len: 0,
                w: 0.0,
            };
            if k.has(ABS) || k.has(FLOAT) {
                item.is = if k.has(ABS) { Is::Abs } else { Is::Float };
                s.items.push(item);
                at = k.next;
                continue;
            }
            match k.kind {
                Kind::Inline => {
                    s.bidi |= self.is_rtl(at);
                    item.is = Is::Open;
                    item.w = if k.has(NO_START) && !self.clones(at) {
                        0.0
                    } else {
                        self.edge(at, basis, !self.is_rtl(at))
                    };
                    s.items.push(item);
                    if item.w != 0.0 {
                        s.extras.push(Extra {
                            off,
                            w: item.w,
                            give: 0.0,
                            close: false,
                        });
                    }
                    if self.clones(at) {
                        let edges = self.both_edges(at, basis);
                        s.clone_edge(off, false, edges);
                    }
                    parent = at;
                    at = k.first;
                    continue;
                }
                Kind::Text | Kind::Break => {
                    let st = self.st(at);
                    let ws = st.text.white_space;
                    s.keeps |= matches!(
                        ws,
                        WhiteSpace::Pre | WhiteSpace::PreWrap | WhiteSpace::BreakSpaces
                    );
                    item.nowrap = nowrap(ws);
                    item.nowrap_before = nowrap(self.st(around).text.white_space);
                    item.break_any = match (st.text.word_break, st.text.overflow_wrap) {
                        _ if st.fine().line_break == LineBreak::Anywhere => Some(true),
                        (WordBreak::BreakWord, _)
                        | (_, OverflowWrap::BreakWord | OverflowWrap::Anywhere) => Some(false),
                        _ => None,
                    }
                    .filter(|_| !item.nowrap);
                    any_break |= item.break_any == Some(true)
                        || st.text.word_break == WordBreak::BreakAll && !item.nowrap;
                    item.len = 1;
                    if k.kind == Kind::Break {
                        item.is = Is::Break;
                        s.items.push(item);
                        let x = *s.sums.last().unwrap_or(&0.0);
                        s.sums.push(x);
                        line_at = x;
                        off += 1;
                    } else {
                        item.len = k.aux;
                        // One item per direction.
                        let end = off + k.aux;
                        if st.text.hyphens == Hyphens::Auto
                            && !item.nowrap
                            && st.text.word_break != WordBreak::BreakAll
                            && item.break_any != Some(true)
                        {
                            if let Some(part) =
                                self.t.text.get(base + off as usize..base + end as usize)
                            {
                                dictionary::collect(part, off, st, &mut s.automatic, &mut budget);
                            }
                        }
                        let style = self.style_on(at, lead);
                        while off < end {
                            let l = level(off);
                            let mut stop = end;
                            if s.bidi {
                                stop = (off..end).find(|&i| level(i) != l).unwrap_or(end);
                            }
                            item.off = off;
                            item.len = stop - off;
                            item.level = l;
                            s.items.push(item);
                            item.nowrap_before = item.nowrap;
                            s.tabs |= self.measure_text(
                                (style, b.style),
                                base,
                                off,
                                stop,
                                l,
                                &mut s.sums,
                                &mut line_at,
                            );
                            if !self.texts.found.is_empty() {
                                s.tall.append(&mut self.texts.found);
                            }
                            off = stop;
                        }
                    }
                }
                _ => {
                    item.is = Is::Atom;
                    item.nowrap_before = nowrap(self.st(around).text.white_space);
                    let m = self.margins(at, basis);
                    let mut atom = Atom {
                        left: m[3],
                        top: m[0],
                        ..Default::default()
                    };
                    if let Some(cb) = cb {
                        let e = self.edges(at, basis);
                        let w = self.width_in(at, cb, basis - m[1] - m[3], &e);
                        let laid = self.layout_root(at, w, None, cb, full);
                        atom.w = w + m[1] + m[3];
                        atom.h = laid.h + m[0] + m[2];
                        let base = match (self.st(at).extra().baseline_source, k.kind) {
                            (BaselineSource::First, _) => laid.first,
                            (BaselineSource::Last, _) => laid.last,
                            (_, Kind::Block)
                                if k.has(CLIP) && crate::finish::scrolls(self.st(at)) =>
                            {
                                None
                            }
                            (_, Kind::Block) => laid.last,
                            _ => laid.first,
                        };
                        let outer = self.st(around);
                        let turn = Turn::inside(outer);
                        // Controls have no lines that are turned like these.
                        let base = base.filter(|_| turn == Turn::None || k.kind != Kind::Control);
                        atom.base = match base.map(|v| v + m[0]) {
                            // Its lines are upside down for layout.
                            Some(v) if turn == Turn::LeftRight => atom.h - v,
                            Some(v) => v,
                            None if turn != Turn::None
                                && Letters::of(&outer.text) != Letters::Along =>
                            {
                                atom.h / 2.0
                            }
                            // As if there were a line at the end of its content.
                            None if k.has(BUTTON) => atom.h - m[2] - e.bottom(),
                            None => atom.h,
                        };
                    } else {
                        item.glued = sticky && k.kind == Kind::Replaced;
                        (atom.min_w, atom.w) = self.contribution(at);
                        s.extras.push(Extra {
                            off,
                            w: 0.0,
                            give: atom.w - atom.min_w,
                            close: false,
                        });
                    }
                    item.w = atom.w;
                    item.len = s.atoms.len() as u32;
                    s.atoms.push(atom);
                    s.items.push(item);
                    let x = *s.sums.last().unwrap_or(&0.0);
                    s.sums.extend([x, x, x + f64::from(atom.w)]);
                    off += 3;
                }
            }
            around = parent;
            at = k.next;
        }

        self.find_breaks(range, s, any_break);
    }

    fn find_breaks(&mut self, range: std::ops::Range<usize>, s: &mut Scratch, any_break: bool) {
        let text = self.t.text.get(range).unwrap_or("");
        let len = text.len() as u32;
        debug_assert_eq!(s.sums.len(), len as usize + 1);
        let content = |i: &Item| matches!(i.is, Is::Text | Is::Break | Is::Atom);
        let size = |i: &Item| if i.is == Is::Atom { 3 } else { i.len };
        let mut items = s.items.iter().filter(|i| content(i)).peekable();
        let breaks = &mut s.breaks;
        let mut add = |i: u32, forced: bool| {
            // The item with the character before the break.
            while items.peek().is_some_and(|k| k.off + size(k) < i) {
                items.next();
            }
            let Some(k) = items.peek() else { return };
            if !forced
                && s.soft
                && i >= 2
                && text.get(i as usize - 2..i as usize) == Some(SHY)
                && self.st(k.id).text.hyphens == Hyphens::None
            {
                return;
            }
            let blocked = if k.off + size(k) > i {
                k.nowrap
            } else {
                let after = k.glued;
                items.next();
                let spaced = i > 0 && text.as_bytes().get(i as usize - 1) == Some(&b' ');
                after
                    || items
                        .peek()
                        .is_some_and(|k| k.nowrap_before || k.glued && !spaced)
            };
            if forced || !blocked {
                breaks.push((i, forced));
            }
        };
        let atoms = s.items.iter().filter(|k| k.is == Is::Atom).map(|k| k.off);
        crate::breaks::find(text, atoms, &mut add, &mut s.simple);
        self.space_breaks(text, s);
        if !text.is_ascii() {
            let mut more = Vec::new();
            for k in s.items.iter().filter(|k| k.is == Is::Text && !k.nowrap) {
                let st = &self.st(k.id).text;
                let lang = st.lang.as_ref().map_or("", |l| l);
                let part = k.off as usize..(k.off + k.len) as usize;
                let rule = (
                    self.st(k.id).fine().line_break,
                    st.word_break == WordBreak::BreakAll,
                );
                crate::breaks::soften(text, part, rule, lang, &mut |i| {
                    more.push((i as u32, false))
                });
            }
            let keeps = |k: &Item| {
                k.is == Is::Text
                    && matches!(
                        self.st(k.id).text.word_break,
                        WordBreak::KeepAll | WordBreak::KeepHangul
                    )
            };
            if s.items.iter().any(keeps) {
                let (mut at, items) = (0, &s.items);
                let kept = |&(i, forced): &(u32, bool)| {
                    while at + 1 < items.len() && (items[at + 1].off < i || !keeps(&items[at])) {
                        at += 1;
                    }
                    let k = &items[at];
                    let near = text.get(..i as usize).zip(text.get(i as usize..));
                    let near = near.and_then(|(a, b)| a.chars().next_back().zip(b.chars().next()));
                    let inside = keeps(k) && k.off < i && i <= k.off + k.len;
                    let hangul = |c: char| matches!(c as u32, 0x1100..=0x11FF | 0x3131..=0x318E | 0xAC00..=0xD7A3);
                    let all = self.st(k.id).text.word_break == WordBreak::KeepAll;
                    forced
                        || !inside
                        || !near.is_some_and(|(a, b)| {
                            crate::breaks::kept_together(a, b) && (all || hangul(a) && hangul(b))
                        })
                };
                s.breaks.retain(kept);
                more.clear();
            }
            if !more.is_empty() {
                s.breaks.append(&mut more);
                s.breaks.sort_unstable_by_key(|b| (b.0, !b.1));
                s.breaks.dedup_by_key(|b| b.0);
            }
        }
        if !s.automatic.is_empty() {
            s.soft = true;
            s.breaks.extend(s.automatic.iter().map(|&at| (at, false)));
            s.breaks.sort_unstable_by_key(|b| (b.0, !b.1));
            s.breaks.dedup_by_key(|b| b.0);
        }
        if any_break {
            for k in s.items.iter().filter(|k| k.is == Is::Text && !k.nowrap) {
                let all = k.break_any == Some(true);
                if !all && self.st(k.id).text.word_break != WordBreak::BreakAll {
                    continue;
                }
                let from = k.off + u32::from(k.off == 0 || all && k.nowrap_before);
                for i in from..k.off + k.len {
                    let ok = |i: usize| match all {
                        true => text.is_char_boundary(i),
                        false => text.get(..i).zip(text.get(i..)).is_some_and(|(a, b)| {
                            let (a, b) = (a.chars().next_back(), b.chars().next());
                            a.zip(b)
                                .is_some_and(|(a, b)| crate::breaks::between_letters(a, b))
                        }),
                    };
                    if s.sums[i as usize] > s.sums[i as usize - 1] && ok(i as usize) {
                        s.breaks.push((i, false));
                    }
                }
            }
            s.breaks.sort_unstable_by_key(|b| (b.0, !b.1));
            s.breaks.dedup_by_key(|b| b.0);
        }
    }

    /// With `white-space: break-spaces` a line can end after every space.
    fn space_breaks(&self, text: &str, s: &mut Scratch) {
        if !s.keeps {
            return;
        }
        let own = |k: &&Item| {
            k.is == Is::Text && self.st(k.id).text.white_space == WhiteSpace::BreakSpaces
        };
        let all = text.as_bytes();
        let mut any = false;
        for k in s.items.iter().filter(own) {
            for i in k.off + 1..=k.off + k.len {
                let i = i as usize;
                let Some(part) = all.get(..i).filter(|_| i < all.len()) else {
                    continue;
                };
                let space = part.last() == Some(&b' ') || crate::letters::trailing_space(part) > 0;
                if space && all[i] != b'\n' {
                    s.breaks.push((i as u32, false));
                    any = true;
                }
            }
        }
        if any {
            s.breaks.sort_unstable_by_key(|b| (b.0, !b.1));
            s.breaks.dedup_by_key(|b| b.0);
        }
    }

    /// Whether an inline box begins on its right side.
    fn is_rtl(&self, id: u32) -> bool {
        self.st(id).text.direction == Direction::Rtl
    }

    /// Margin, border and padding on one side of an inline box.
    fn edge(&self, id: u32, basis: f32, left: bool) -> f32 {
        let (e, m) = (self.edges(id, basis), self.margins(id, basis));
        if left {
            m[3] + e.left()
        } else {
            m[1] + e.right()
        }
    }

    /// Whether each line of an inline box has all of its edges. A part of it
    /// between blocks that has nothing in it has none.
    fn clones(&self, id: u32) -> bool {
        let extra = self.st(id).rare.extra.as_deref();
        extra.is_some_and(|x| x.box_decoration_break == BoxDecorationBreak::Clone)
            && !(self.t.b(id).has(NO_START | NO_END) && self.is_bare(id))
    }

    /// Whether there are only empty inline boxes in one.
    #[cold]
    fn is_bare(&self, id: u32) -> bool {
        let mut open = vec![id];
        // Looking at more than a few is not worth it.
        for _ in 0..32 {
            let Some(at) = open.pop() else { return true };
            for k in self.t.children(at) {
                let has_edges =
                    || self.edge(k, 0.0, true) != 0.0 || self.edge(k, 0.0, false) != 0.0;
                if self.t.b(k).kind != Kind::Inline || has_edges() || open.len() > 32 {
                    return false;
                }
                open.push(k);
            }
        }
        false
    }

    /// The edges where an inline box starts and where it ends.
    fn both_edges(&self, id: u32, basis: f32) -> (f32, f32) {
        let rtl = self.is_rtl(id);
        (self.edge(id, basis, !rtl), self.edge(id, basis, rtl))
    }

    /// Shapes `off..end` of the context's text and appends its prefix sums.
    #[allow(clippy::too_many_arguments)]
    fn measure_text(
        &mut self,
        (style, root): (u32, u32),
        base: usize,
        off: u32,
        end: u32,
        level: u8,
        sums: &mut Vec<f64>,
        line_at: &mut f64,
    ) -> bool {
        let info = self.texts.index(style, self.styles, self.fonts);
        let (off, end) = (off as usize, end as usize);
        let text = self.t.text.get(base + off..base + end).unwrap_or("");
        if level.is_multiple_of(2) {
            let tabs = self.texts.widths(info, text, sums, self.fonts);
            if tabs {
                self.widen_tabs((style, root), off, end, base, sums, line_at);
            }
            return tabs || self.texts.letters(info) == Letters::Combined;
        }
        let runs = self.texts.shape(info, true, text, self.fonts);
        let t = &mut self.texts;
        t.faces.note(info, &runs, off, &mut t.found, self.fonts);
        let mut x = sums.last().copied().unwrap_or(0.0);
        // Bytes inside a cluster repeat its start, which marks them as
        // places where the text cannot be cut.
        sums.resize(end + 1, f64::NAN);
        for run in runs.iter() {
            let n = run.glyphs.len();
            let glyph = |i: usize| {
                if run.is_rtl() {
                    &run.glyphs[n - 1 - i]
                } else {
                    &run.glyphs[i]
                }
            };
            let mut i = 0;
            while i < n {
                let start = glyph(i).cluster as usize;
                let mut w = 0.0;
                while i < n && glyph(i).cluster as usize == start {
                    w += f64::from(glyph(i).x_advance);
                    i += 1;
                }
                let stop = if i < n {
                    glyph(i).cluster as usize
                } else {
                    run.text_range.end
                };
                for b in start + 1..stop {
                    if let Some(v) = sums.get_mut(off + b) {
                        *v = x;
                    }
                }
                x += w;
                if let Some(v) = sums.get_mut(off + stop) {
                    *v = x;
                }
            }
        }
        // Without a usable font there are no runs.
        let mut last = sums[off];
        for v in &mut sums[off..=end] {
            if v.is_nan() {
                *v = last;
            }
            last = *v;
        }
        self.widen_tabs((style, root), off, end, base, sums, line_at);
        true
    }

    /// Moves what follows a tab to the next tab stop.
    fn widen_tabs(
        &mut self,
        (style, root): (u32, u32),
        off: usize,
        end: usize,
        base: usize,
        sums: &mut [f64],
        line_at: &mut f64,
    ) {
        let text = self.t.text.get(base + off..base + end).unwrap_or("");
        if text.bytes().any(|b| b == b'\t' || b == b'\n') {
            let font = self.texts.info(root, self.styles, self.fonts);
            let stop = f64::from(match self.styles[style as usize].text.tab_size {
                px if px < 0.0 => -px,
                n => (font.space + font.letter_spacing) * n,
            });
            let info = self.texts.index(root, self.styles, self.fonts);
            let zero = self.texts.shape(info, false, "0", self.fonts);
            let least = f64::from(zero.iter().map(|r| r.advance).sum::<f32>()) / 2.0;
            let mut added = 0.0;
            // The width of a tab itself does not matter.
            let mut own = None;
            for (i, c) in text.bytes().enumerate() {
                let before = sums[off + i];
                if let Some(x) = own.take() {
                    added -= before - x;
                }
                let x = before + added;
                sums[off + i] = x;
                if c == b'\t' {
                    own = Some(before);
                    if stop > 0.0 {
                        let mut w = stop - (x - *line_at).rem_euclid(stop);
                        if w < least {
                            w += stop * ((least - w) / stop).ceil();
                        }
                        added += w;
                    }
                } else if c == b'\n' {
                    *line_at = x;
                }
            }
            if let Some(x) = own {
                added -= sums[end] - x;
            }
            sums[end] += added;
        }
    }

    // ----- intrinsic widths -----

    /// Min-content and max-content width of inline content.
    pub fn measure_inline(&mut self, id: u32) -> (f32, f32) {
        let (mut min, mut max) = (0.0f32, 0.0f32);
        let leads = self.t.has_lead(id);
        // The first word and the first line may have other letters.
        for lead in [false, true] {
            if !lead || leads {
                let v = self.measure_as(id, lead);
                (min, max) = (min.max(v.0), max.max(v.1));
            }
        }
        (min, max)
    }

    /// The same with the styles of the first line, but only for that, or for
    /// all lines without them.
    #[inline]
    fn measure_as(&mut self, id: u32, lead: bool) -> (f32, f32) {
        let mut s = self.scratch.pop().unwrap_or_default();
        s.lead = lead;
        self.gather(id, &mut s, None, false);
        let base = self
            .t
            .ifcs
            .get(self.t.b(id).aux as usize)
            .map_or(0, |i| i.text);
        let len = s.sums.len().saturating_sub(1) as u32;
        let indent = self.st(id).text.text_indent.to_px().map_or(0.0, finite);
        let (mut min, mut max) = (0.0f32, 0.0f32);
        let mut line = indent;
        let mut floats = 0.0;
        for i in 0..s.items.len() {
            let k = s.items[i];
            match k.is {
                Is::Float => {
                    let (a, z) = self.contribution(k.id);
                    min = min.max(a);
                    floats += z;
                }
                // `anywhere` counts for the minimum, `break-word` does not.
                Is::Text if k.break_any == Some(false) => {
                    let t = &self.st(k.id).text;
                    if t.overflow_wrap == OverflowWrap::Anywhere
                        || t.word_break == WordBreak::BreakWord
                    {
                        s.items[i].break_any = Some(true);
                    }
                }
                _ => {}
            }
        }
        let any = s.items.iter().any(|k| k.break_any == Some(true));
        let (mut p, mut x, mut i) = (0u32, 0, 0);
        while i <= s.breaks.len() {
            let (q, forced) = s.breaks.get(i).copied().unwrap_or((len, true));
            let (extra, give) = take_extras(&s.extras, &mut x, q, q == len);
            let w = s.width(p, q) + extra;
            let trail = s.width(self.trimmed(base, p, q, &s), q);
            let word = if any && w - trail > min && s.breaks_anywhere(p, q) {
                // One character at a time.
                let (mut from, mut widest) = (p, 0.0f32);
                for b in p + 1..=q {
                    if b == q || s.cuts(b, Some(true)) {
                        widest = widest.max(s.width(from, b));
                        from = b;
                    }
                }
                widest
            } else {
                w - give - trail
            };
            let hyphen = self.hyphen(&s, base, q);
            let around = s.cloned(p).1 + s.cloned(q).0;
            if !lead || p == 0 {
                min = min.max(word + hyphen + around + if p == 0 { indent } else { 0.0 });
            }
            line += w;
            // Preserved spaces there only take no room if there is none.
            let keeps = (forced || q == len) && trail > 0.0 && self.ends_wrapped(q, &s);
            max = max.max(if keeps { line } else { line - trail });
            if forced {
                let (end, start) = s.cloned(q);
                max = max.max(line - trail + end);
                line = start;
                if lead {
                    break;
                }
            }
            p = q;
            i += 1;
        }
        self.scratch.push(s);
        (min, max + floats)
    }

    /// `q` moved back over spaces that take no room at the end of a line.
    #[inline]
    fn trimmed(&self, base: u32, p: u32, q: u32, s: &Scratch) -> u32 {
        let text = self.t.text.as_bytes();
        let last = text.get((base + q).wrapping_sub(1) as usize);
        if p >= q || last.is_some_and(|b| *b > b' ' && *b < 0x80) {
            return q;
        }
        // Most other pieces of text end with one space.
        if q > p + 1 && !s.keeps && last == Some(&b' ') {
            let before = text.get((base + q - 2) as usize);
            if before.is_some_and(|b| *b > b' ' && *b < 0x80) {
                return q - 1;
            }
        }
        self.trim_end(base, p, q, s)
    }

    #[inline(never)]
    fn trim_end(&self, base: u32, p: u32, q: u32, s: &Scratch) -> u32 {
        let text = self.t.text.as_bytes();
        let mut e = q;
        while e > p {
            match text.get((base + e - 1) as usize) {
                Some(b' ' | b'\n') => e -= 1,
                Some(b'\t' | 0x80..=0x9F) => {
                    let all = &text[..(base + e) as usize];
                    match crate::letters::trailing_space(all) {
                        0 => break,
                        n => e -= n.min(e - p),
                    }
                }
                _ => break,
            }
        }
        if e == q || !s.keeps {
            return e;
        }
        match self.space_before(q, s) {
            Some(WhiteSpace::Pre | WhiteSpace::BreakSpaces) => {
                let newline = text.get((base + q - 1) as usize) == Some(&b'\n');
                q - u32::from(newline)
            }
            _ => e,
        }
    }

    /// How the last text before `q` treats spaces.
    fn space_before(&self, q: u32, s: &Scratch) -> Option<WhiteSpace> {
        // Items are sorted; the last one that starts before `q` has the space.
        let i = s.items.partition_point(|k| k.off < q);
        let text = s.items[..i].iter().rev().find(|k| k.is == Is::Text);
        text.map(|k| self.st(k.id).text.white_space)
    }

    fn ends_wrapped(&self, q: u32, s: &Scratch) -> bool {
        s.keeps && self.space_before(q, s) == Some(WhiteSpace::PreWrap)
    }

    /// How far spaces in `e..q` show at the end of a line with some room
    /// left, although they do not count.
    #[cold]
    fn hanging(&self, base: u32, e: u32, q: u32, room: f32, s: &Scratch) -> u32 {
        let text = self.t.text.as_bytes();
        let part = text.get((base + e) as usize..(base + q) as usize);
        let part = part.unwrap_or_default();
        // Ordinary ones are left out where there is no room.
        let other = part.iter().rposition(|b| *b >= 0x80).map_or(0, |i| i + 1);
        let len = match self.space_before(q, s) {
            Some(WhiteSpace::PreWrap) => part.len(),
            _ => other,
        };
        let least = e + other as u32;
        let end = (least..=e + len as u32)
            .rev()
            .find(|&i| s.width(e, i) <= room + EPS);
        let end = end.unwrap_or(least);
        match end > e && text.get((base + end - 1) as usize) == Some(&b'\n') {
            true => end - 1,
            false => end,
        }
    }

    // ----- lines -----

    #[allow(clippy::too_many_arguments)]
    pub fn layout_inline(
        &mut self,
        id: u32,
        fl: &mut Flow,
        px: f32,
        cx: f32,
        cw: f32,
        ch: Option<f32>,
        full: bool,
    ) {
        // Columns move the lines afterwards, and floats may be in their way.
        let alone = self.memory.all && self.across.is_none() && self.clamp.is_none();
        if alone {
            let same = |l: &&Lined| {
                l.fits(cw)
                    && (l.left, l.ch) == (cx - px, ch)
                    && fl.floats.for_lines().shape(cx, fl.here(), l.h) == l.floats
                    && self.fits(l.depth)
            };
            if let Some(l) = self.memory.lines(id).filter(same).copied() {
                self.reuse(l.depth);
                fl.settle();
                for b in [l.first, l.last].into_iter().flatten() {
                    fl.baseline(fl.y + b);
                }
                fl.y += l.h;
                return;
            }
        }
        if self.pause() {
            return;
        }
        let mut s = self.scratch.pop().unwrap_or_default();
        // What comes after a first line with a style of its own is gathered
        // before it. In a loop, as the compiler makes slower code of a function
        // this large if one more place calls it.
        let mut rest = None;
        let lead = self.t.has_lead(id);
        loop {
            s.lead = rest.is_some();
            let last = s.lead == lead;
            self.gather(id, &mut s, Some(Cb { w: cw, h: ch }), full && last);
            if last {
                break;
            }
            let next = self.scratch.pop().unwrap_or_default();
            rest = Some(std::mem::replace(&mut s, next));
        }
        if self.stopped {
            // The boxes on its lines may have another size already.
            self.memory.forget_lines(id);
            self.scratch.push(s);
            return;
        }
        if !self.t.hidden.is_empty() {
            for k in &s.items {
                self.show(k.id);
            }
        }
        let solid = s.items.iter().any(|k| match k.is {
            Is::Text | Is::Break | Is::Atom => true,
            Is::Open | Is::Close => k.w != 0.0,
            _ => false,
        });
        if self.memory.all {
            self.memory.forget_lines(id);
        }
        if solid {
            let around = (fl.first.take(), fl.last.take());
            fl.settle();
            let (y, count) = (fl.y, fl.floats.count());
            (s.trimmed, s.hung) = (0.0, false);
            let range = self.fill_lines(id, &mut s, rest, fl, px, cx, cw, ch, full);
            fl.y -= s.trimmed;
            if self.stopped {
                self.scratch.push(s);
                return;
            }
            if alone && full && fl.floats.count() == count {
                let floats = fl.floats.for_lines().shape(cx, y, fl.y - y);
                let lines = Lined {
                    w: cw,
                    left: cx - px,
                    ch,
                    h: fl.y - y,
                    floats,
                    first: fl.first.map(|v| v - y),
                    last: fl.last.map(|v| v - y),
                    range: match floats == 0 && !lead && !s.hung && self.scales(id, &s) {
                        true => range,
                        false => (f32::INFINITY, 0.0),
                    },
                    depth: self.depth(),
                };
                self.memory.set_lines(id, lines);
            }
            fl.first = around.0.or(fl.first);
            fl.last = fl.last.or(around.1);
        } else {
            for k in &s.items {
                match k.is {
                    Is::Float => self.place_float(k.id, fl, px, cx, cw, ch, None, full),
                    Is::Abs | Is::Open => {
                        let y = fl.inner_y();
                        let x = match k.is == Is::Abs && self.st(k.id).layout.from_line {
                            // Where the line would have it, were there more.
                            true => {
                                let st = self.st(id);
                                let rtl = st.text.direction == Direction::Rtl;
                                let (l, r) = fl.line_room(cx, cx + cw);
                                self::alone(align_last(st), rtl, l, r)
                            }
                            false => cx,
                        };
                        let b = self.t.m(k.id);
                        (b.x, b.y) = (x - px, y);
                        if k.is == Is::Open {
                            (b.w, b.h) = (0.0, 0.0);
                        }
                    }
                    _ => {}
                }
            }
        }
        if self.stopped {
            self.scratch.push(s);
            return;
        }
        self.worked(1 + s.sums.len() as u32 / 128);
        if full {
            let frags = self.t.frags.len() as u32;
            let start = self.t.lines.len() as u32;
            for l in &s.lines {
                push(
                    &mut self.t.lines,
                    Line {
                        frag_start: l.frag_start + frags,
                        frag_end: l.frag_end + frags,
                        ..*l
                    },
                );
            }
            for f in &s.frags {
                push(&mut self.t.frags, *f);
            }
            let aux = self.t.b(id).aux as usize;
            let end = self.t.lines.len() as u32;
            if let Some(i) = self.t.ifcs.get_mut(aux) {
                (i.line_start, i.line_end) = (start, end);
            }
        }
        self.scratch.push(s);
    }

    /// Whether the width of a block only matters to its lines by where they
    /// break: nothing on them is placed or sized by it.
    fn scales(&self, id: u32, s: &Scratch) -> bool {
        let st = self.st(id);
        let left = |a| {
            matches!(
                a,
                TextAlign::Start | TextAlign::Left | TextAlign::LegacyLeft
            )
        };
        let left = left(st.text.text_align) && left(align_last(st));
        let plain = |k: &Item| match k.is {
            Is::Text | Is::Break | Is::Close | Is::Abs => true,
            Is::Atom | Is::Float => false,
            Is::Open => {
                let (st, p) = (self.st(k.id), self.st(k.id).padding());
                let m = st.margin();
                let wide =
                    |l: &LengthOrAuto| matches!(l, LengthOrAuto::Length(l) if l.has_percent());
                st.layout.position == Position::Static
                    && ![p.top, p.right, p.bottom, p.left]
                        .iter()
                        .any(|v| v.has_percent())
                    && ![m.right, m.left].into_iter().any(wide)
            }
        };
        left && !s.bidi
            && !s.soft
            && !st.text.text_indent.has_percent()
            && st.text.text_wrap_style == TextWrapStyle::Auto
            && s.items.iter().all(plain)
    }

    /// Returns the smallest width at which the lines are the same, and the
    /// one from which on they are not. That is only right if the block
    /// [`scales`](Self::scales).
    #[allow(clippy::too_many_arguments)]
    fn fill_lines(
        &mut self,
        id: u32,
        s: &mut Scratch,
        mut rest: Option<Box<Scratch>>,
        fl: &mut Flow,
        px: f32,
        cx: f32,
        cw: f32,
        ch: Option<f32>,
        full: bool,
    ) -> (f32, f32) {
        fl.settle();
        let style = self.style_on(id, s.lead);
        let st = self.st(id);
        let font = self.font(style);
        let base = self.t.ifcs[self.t.b(id).aux as usize].text;
        let len = s.sums.len() as u32 - 1;
        // An anonymous block shows the clamping of its parent.
        let owner = if self.t.b(id).node == 0 && self.t.b(id).parent != NONE {
            self.t.b(id).parent
        } else {
            id
        };
        let cut = match self.t.b(owner).kind {
            Kind::Control => self.control_cut(owner),
            _ if self.t.b(owner).has(CLIP) => &self.st(owner).rare.text_overflow,
            _ => &TextOverflow::Clip,
        };
        // How many lines may come.
        let clamp = self.clamp.as_ref().map_or(u32::MAX, |c| c.left.max(1));
        let mut cx_lines = Lines {
            id,
            px,
            cx,
            cw,
            top: fl.top(),
            root: Open {
                id,
                style,
                font,
                shift: 0.0,
                group: 0,
                dx: 0.0,
                dy: 0.0,
                entry: NONE,
                filled: false,
            },
            align: st.text.text_align,
            align_last: align_last(st),
            ellipsis: *cut != TextOverflow::Clip,
            dots: match cut {
                TextOverflow::String(s) => Some(in_one_line(s)),
                _ => None,
            },
            // List items have full lines even then.
            quirks: self.quirks && self.st(id).layout.display != lean_style::Display::ListItem,
        };
        if !self.t.cuts.is_empty() {
            self.t.cuts.remove(&id);
        }
        let mut strut = font.line_height().max(1.0);
        let mut indent = finite(st.text.text_indent.resolve(cw));
        let space = |fl: &Flow, strut: f32| {
            let (l, r) = fl.floats.for_lines().space(fl.y, strut);
            (cx.max(l), (cx + cw).min(r))
        };
        let rtl = st.text.direction == Direction::Rtl;
        let inside = |l: f32, r: f32, indent: f32| match rtl {
            true => (l, r - indent),
            false => (l + indent, r),
        };
        let (mut l, mut r) = space(fl, strut);
        // Limits on the width at which the breaks are the same.
        let (mut least, mut most) = (0.0f32, f32::INFINITY);
        let mut late: Vec<u32> = Vec::new();
        let mut float_at = 0;
        let (mut start, mut p) = (0u32, 0u32);
        let (mut used, mut trail) = (0.0f32, 0.0f32);
        let mut extra_at = 0;
        let mut lines = 0;
        let mut i = 0;
        // `text-wrap: balance` breaks earlier than it has to.
        let balanced = st.text.text_wrap_style == TextWrapStyle::Balance
            && (l, r) == (cx, cx + cw)
            && clamp == u32::MAX;
        let mut measure = match balanced {
            true => self.balanced_width(s, base, cw, indent),
            false => f32::INFINITY,
        };
        // `pretty`: where to break early for a longer last line.
        let early = match st.text.text_wrap_style == TextWrapStyle::Pretty
            && (l, r) == (cx, cx + cw)
            && clamp == u32::MAX
        {
            true => self.pretty_break(s, base, cw, indent),
            false => None,
        };

        'text: while i <= s.breaks.len() {
            if lines > 0 && rest.is_some() {
                // The same content in its own style, from here on.
                let mut own = rest.take().unwrap_or_default();
                s.swap_content(&mut own);
                self.scratch.push(own);
                let style = self.t.b(id).style;
                (cx_lines.root.style, cx_lines.root.font) = (style, self.font(style));
                strut = cx_lines.root.font.line_height().max(1.0);
                (l, r) = space(fl, strut);
                i = s.breaks.partition_point(|b| b.0 <= start);
                extra_at = 0;
                if start > 0 {
                    take_extras(&s.extras, &mut extra_at, start, false);
                }
                (p, used, trail) = (start, s.cloned(start).1, 0.0);
            }
            let last = i == s.breaks.len();
            let (q, forced) = s.breaks.get(i).copied().unwrap_or((len, false));
            if early == Some(p) && start < p {
                measure = 0.0;
            }
            // Floats anchored in or before this piece.
            while float_at < s.items.len() {
                let k = s.items[float_at];
                if k.off >= q && !last {
                    break;
                }
                float_at += 1;
                if k.is != Is::Float {
                    continue;
                }
                // The part of the word before the float needs room, too.
                let end = k.off.clamp(p, q);
                let before = s.width(p, self.trimmed(base, p, end, s));
                let taken = match before > 0.0 {
                    true => used + before,
                    false => used - trail,
                };
                let fits = start == p && before <= 0.0
                    || taken + indent + self.float_width(k.id, cw) <= r - l + EPS;
                if fits && late.is_empty() {
                    self.place_float(k.id, fl, px, cx, cw, ch, Some(fl.y), full);
                    (l, r) = space(fl, strut);
                } else {
                    late.push(k.id);
                }
            }
            let mut w = s.width(p, q) + take_extras(&s.extras, &mut extra_at, q, last).0;
            let mut tail = s.width(self.trimmed(base, p, q, s), q);
            if s.soft && !last {
                let hyphen = self.hyphen(s, base, q);
                if hyphen > 0.0 {
                    // No hyphen if the rest of the word fits, too.
                    let mut k = i + 1;
                    let mut end = q;
                    // A long sequence of discretionary breaks must not
                    // rescan the entire remaining word at every break.
                    while k - i <= 32 && (end == q || self.hyphen(s, base, end) > 0.0) {
                        end = s.breaks.get(k).map_or(len, |b| b.0);
                        k += 1;
                        if end == len {
                            break;
                        }
                    }
                    let whole = s.width(p, self.trimmed(base, p, end, s));
                    if used + whole > r - l - indent + EPS {
                        tail -= hyphen;
                    }
                }
            }
            // What boxes that go on need after this piece.
            let close = s.cloned(q).0;
            // Without what comes next on the line.
            let mut before = (l, r);
            loop {
                if !(s.atoms.is_empty() && s.tall.is_empty()) && !fl.floats.is_empty() {
                    let tall = self.tallest(s, start, q);
                    before = (l, r);
                    if tall > strut {
                        (l, r) = space(fl, tall);
                    }
                }
                let room = (r - l).min(measure) - indent - close;
                if used + w - tail <= room + EPS || (p == q && start == p) {
                    break;
                }
                if start < p {
                    most = most.min(used + w - tail + indent);
                    let end = if lines + 1 == clamp {
                        End::Clamped(true)
                    } else {
                        End::Soft
                    };
                    let (l0, r0) = match s.atoms.is_empty() && s.tall.is_empty() {
                        true => (l, r),
                        false => before,
                    };
                    let (a, z) = inside(l0, r0, indent);
                    if end == End::Clamped(true) {
                        p = self.end_clamped(&mut cx_lines, s, base, (start, p), z - a);
                    }
                    self.finish_line(&cx_lines, s, fl, start, p, end, a, z);
                    lines += 1;
                    if end == End::Clamped(true) {
                        break 'text;
                    }
                    for f in late.drain(..) {
                        self.place_float(f, fl, px, cx, cw, ch, Some(fl.y), full);
                    }
                    (l, r) = space(fl, strut);
                    (start, used, indent) = (p, s.cloned(p).1, 0.0);
                    if early.is_some() {
                        measure = f32::INFINITY;
                    }
                    if rest.is_some() {
                        continue 'text;
                    }
                    continue;
                }
                // Nothing on the line yet.
                if l > cx || r < cx + cw {
                    if let Some(y) = fl.floats.for_lines().below(fl.y) {
                        fl.y = y;
                        (l, r) = space(fl, strut);
                        continue;
                    }
                }
                let near = s.items.partition_point(|k| k.off < q);
                let any = s.items[..near]
                    .iter()
                    .rev()
                    .take_while(|k| k.is != Is::Text || k.off + k.len > p)
                    .any(|k| k.is == Is::Text && k.break_any.is_some());
                if !any {
                    break;
                }
                let extra = w - s.width(p, q);
                let mut cut = p;
                for b in p + 1..q {
                    let ok = self.t.text.is_char_boundary((base + b) as usize)
                        && s.sums[b as usize] > s.sums[b as usize - 1]
                        && s.cuts(b, None);
                    if ok {
                        if cut > p && used + s.width(p, b) + extra > room + EPS {
                            break;
                        }
                        cut = b;
                    }
                }
                if cut == p {
                    break;
                }
                least = f32::INFINITY;
                used += s.width(p, cut);
                w -= s.width(p, cut);
                p = cut;
                tail = tail.min(w);
            }
            used += w;
            trail = tail;
            p = q;
            i += 1;
            // With negative margins later pieces can make a line shorter.
            least = least.max(used - trail + indent);
            if forced {
                let (a, z) = inside(l, r, indent);
                let (mut to, mut end) = (q, End::Forced);
                if lines + 1 == clamp && (q < len || self.goes_on(id)) {
                    end = End::Clamped(false);
                    to = self.end_clamped(&mut cx_lines, s, base, (start, q), z - a);
                }
                self.finish_line(&cx_lines, s, fl, start, to, end, a, z);
                lines += 1;
                self.clear_after_break(s, fl);
                for f in late.drain(..) {
                    self.place_float(f, fl, px, cx, cw, ch, Some(fl.y), full);
                }
                if lines == clamp {
                    break;
                }
                (l, r) = space(fl, strut);
                (start, used, trail, indent) = (q, s.cloned(q).1, 0.0, 0.0);
            }
        }
        if clamp != u32::MAX || cx_lines.ellipsis && least > cw || !s.clones.is_empty() {
            least = f32::INFINITY;
        }
        if lines == clamp {
            self.leave_out(s, float_at, (cx - px, fl.y));
        }
        if s.next < s.items.len() && lines < clamp {
            let (a, z) = inside(l, r, indent);
            let (mut to, mut end) = (len, End::Last);
            if lines + 1 == clamp && self.goes_on(id) {
                end = End::Clamped(false);
                to = self.end_clamped(&mut cx_lines, s, base, (start, len), z - a);
            }
            self.finish_line(&cx_lines, s, fl, start, to, end, a, z);
            self.clear_after_break(s, fl);
            if end == End::Clamped(false) {
                self.leave_out(s, float_at, (cx - px, fl.y));
            }
        }
        for f in late {
            self.place_float(f, fl, px, cx, cw, ch, Some(fl.y), full);
        }
        self.scratch.extend(rest);
        // Not where rounding could matter.
        (least - EPS + 0.01, most - EPS - 0.01)
    }

    /// Where the last line that shows ends, so that there is room for what
    /// comes after it: at a place where a line can end if possible.
    fn end_clamped(
        &mut self,
        cx: &mut Lines,
        s: &Scratch,
        base: u32,
        (start, end): (u32, u32),
        room: f32,
    ) -> u32 {
        let Some(c) = &mut self.clamp else {
            return end;
        };
        c.done = true;
        let root = c.root;
        cx.ellipsis = true;
        cx.dots = Some(
            self.st(root)
                .extra()
                .block_ellipsis
                .as_ref()
                .map_or_else(|| "".into(), in_one_line),
        );
        cx.dots.take_if(|d| &**d == "\u{2026}");
        if self.st(root).extra().continue_ == Continue::Legacy {
            // As in other browsers, `-webkit-line-clamp` cuts between letters.
            return end;
        }
        let room = room - self.dots(cx);
        let fits = |b: u32| {
            let i = s.extras.partition_point(|x| x.off < start);
            let extras = s.extras[i..].iter().take_while(|x| x.off < b);
            let extra: f32 = extras.map(|x| x.w).sum();
            s.width(start, self.trimmed(base, start, b, s)) + extra <= room + EPS
        };
        if fits(end) {
            return end;
        }
        let i = s.breaks.partition_point(|b| b.0 < end);
        let other = s.breaks[..i].iter().rev().map(|b| b.0);
        other
            .take_while(|b| *b > start)
            .find(|b| fits(*b))
            .unwrap_or(end)
    }

    /// The width of what stands for text that is cut off.
    fn dots(&mut self, cx: &Lines) -> f32 {
        let info = self.texts.index(cx.root.style, self.styles, self.fonts);
        let dots = cx.dots.as_deref().unwrap_or("\u{2026}");
        let runs = self.texts.shape(info, false, dots, self.fonts);
        runs.iter().map(|r| r.advance).sum()
    }

    /// What is cut off has no place, whatever it had before.
    /// Boxes without a line are where the next one would begin.
    fn leave_out(&mut self, s: &Scratch, float_at: usize, (x, y): (f32, f32)) {
        for (i, k) in s.items.iter().enumerate().skip(s.next) {
            match k.is {
                Is::Float if i >= float_at => self.hide(k.id),
                Is::Atom => self.hide(k.id),
                Is::Abs => {
                    let b = self.t.m(k.id);
                    (b.x, b.y) = (x, y);
                }
                Is::Open => {
                    self.t.hidden.insert(k.id);
                    let b = self.t.m(k.id);
                    (b.x, b.y, b.w, b.h) = (0.0, 0.0, 0.0, 0.0);
                }
                _ => {}
            }
        }
    }

    /// The height of the highest box or font on a part of a line.
    fn tallest(&self, s: &Scratch, from: u32, to: u32) -> f32 {
        let at = s.items.partition_point(|k| k.off < from);
        let boxes = s.items[at..]
            .iter()
            .take_while(|k| k.off < to)
            .filter(|k| k.is == Is::Atom)
            .map(|k| s.atoms[k.len as usize].h);
        let fonts = strays::within(&s.tall, from, to);
        let fonts = fonts.iter().map(|t| t.above + t.below);
        boxes.chain(fonts).fold(0.0, f32::max)
    }

    /// The background of a first line with a style of its own. `at` is the left
    /// edge, twice the middle and the baseline of the line.
    #[cold]
    fn lead_frag(
        &self,
        cx: &Lines,
        font: FontInfo,
        (x, middle, baseline): (f32, f32, f32),
        w: f32,
        flips: bool,
        frags: &mut Vec<Frag>,
    ) {
        let Some(l) = self.t.leads.get(&cx.id) else {
            return;
        };
        if plain(&self.styles[l.line as usize]) {
            return;
        }
        let (up, y) = match flips {
            true => (font.descent, middle - baseline),
            false => (font.ascent, baseline),
        };
        frags.push(Frag {
            id: cx.id,
            a: 0,
            b: 0,
            x: x - cx.px,
            y: y - up - cx.top,
            w,
            h: font.ascent + font.descent,
            kind: FragKind::Box,
            rtl: false,
            ellipsis: Dots::No,
            hyphen: false,
        });
    }

    /// A box and everything inside is nowhere, as if it was new.
    pub fn unplace(&mut self, id: u32) {
        // What is inside may have been measured without having a place.
        let mut stack = vec![id];
        while let Some(at) = stack.pop() {
            let b = *self.t.b(at);
            if b.kind != Kind::Text {
                stack.extend(self.t.children(at));
            }
            if b.has(INLINE_KIDS) {
                if let Some(i) = self.t.ifcs.get_mut(b.aux as usize) {
                    (i.line_start, i.line_end) = (0, 0);
                }
            }
            if (b.x, b.y, b.w, b.h) != (0.0, 0.0, 0.0, 0.0) {
                self.memory.forget(at);
                let b = self.t.m(at);
                (b.x, b.y, b.w, b.h) = (0.0, 0.0, 0.0, 0.0);
            }
        }
    }

    /// The smallest width at which a few lines of plain text do not become
    /// more than at `cw`; infinite if the text is not that simple.
    fn balanced_width(&self, s: &Scratch, base: u32, cw: f32, indent: f32) -> f32 {
        /// Longer paragraphs are left alone.
        const MOST: u32 = 6;
        let odd = s.soft
            || s.lead
            || s.breaks.iter().any(|b| b.1)
            || s.extras.iter().any(|e| e.w != 0.0)
            || s.items.iter().any(|k| k.is == Is::Float);
        if odd {
            return f32::INFINITY;
        }
        let len = s.sums.len() as u32 - 1;
        // Lines at some width, or `None` if they are too many or a word is
        // too long.
        let lines = |most: u32, room: f32| {
            let (mut n, mut start, mut last) = (1, 0, 0);
            let mut left = room - indent;
            for q in s.breaks.iter().map(|b| b.0).chain([len]) {
                if s.width(start, self.trimmed(base, last, q, s)) > left + EPS {
                    if last == start {
                        return None;
                    }
                    (n, start, left) = (n + 1, last, room);
                    if n > most || s.width(start, self.trimmed(base, last, q, s)) > left + EPS {
                        return None;
                    }
                }
                last = q;
            }
            Some(n)
        };
        let Some(n) = lines(MOST, cw).filter(|n| *n > 1) else {
            return f32::INFINITY;
        };
        let (mut low, mut high) = (cw / n as f32 / 2.0, cw);
        while high - low > 1.0 {
            let middle = low + (high - low) / 2.0;
            if !(low < middle && middle < high) {
                break;
            }
            match lines(n, middle) {
                Some(_) => high = middle,
                None => low = middle,
            }
        }
        high
    }

    /// The place in front of the last word that fits on the last line but one
    /// if the last line is too short without that word.
    fn pretty_break(&self, s: &Scratch, base: u32, cw: f32, indent: f32) -> Option<u32> {
        let odd = s.soft
            || s.lead
            || s.breaks.iter().any(|b| b.1)
            || s.extras.iter().any(|e| e.w != 0.0)
            || s.items.iter().any(|k| k.is == Is::Float);
        if odd {
            return None;
        }
        let len = s.sums.len() as u32 - 1;
        // The start of the line, the last break on it, and the last ones of
        // the line before.
        let (mut start, mut last, mut left) = (0, 0, cw - indent);
        let (mut word, mut before) = (0, None);
        for q in s.breaks.iter().map(|b| b.0).chain([len]) {
            if s.width(start, self.trimmed(base, last, q, s)) > left + EPS {
                if last == start {
                    return None;
                }
                before = Some((start, word));
                (start, left) = (last, cw);
                if s.width(start, self.trimmed(base, last, q, s)) > left + EPS {
                    return None;
                }
            }
            (word, last) = (last, q);
        }
        let end = self.trimmed(base, start, len, s);
        let (first, word) = before?;
        // A single word can be stranded even if it is fairly wide.
        let single =
            s.breaks.partition_point(|b| b.0 <= start) == s.breaks.partition_point(|b| b.0 < end);
        let short = (single || s.width(start, end) < cw / 3.0) && word > first;
        let fits = s.width(word, end) <= cw && s.width(first, word) > cw / 2.0;
        (short && fits).then_some(word)
    }

    /// `<br clear>`.
    fn clear_after_break(&mut self, s: &mut Scratch, fl: &mut Flow) {
        let Some(k) = s.items[..s.next].iter().rev().find(|k| k.is != Is::Close) else {
            return;
        };
        if k.is == Is::Break {
            let c = self.st(k.id).layout.clear;
            if c != Clear::None {
                // Nothing is cut off above the floats.
                let y = fl.y - std::mem::take(&mut s.trimmed);
                fl.y = y.max(fl.floats.clear(c));
            }
        }
    }

    /// The state of an inline box inside `parent`.
    fn open_inline(
        &mut self,
        id: u32,
        parent: &Open,
        groups: &mut Vec<Group>,
        cb: Cb,
        lead: bool,
    ) -> Open {
        let st = self.st(id);
        let style = self.style_on(id, lead);
        let font = self.font(style);
        let (dx, dy) = self.relative_offset(id, cb);
        let mut o = Open {
            id,
            style,
            font,
            shift: parent.shift,
            group: parent.group,
            dx: parent.dx + dx,
            dy: parent.dy + dy,
            entry: NONE,
            filled: false,
        };
        let (shift, group) = vertical(
            &st.layout.vertical_align,
            parent,
            font.above,
            font.below,
            &font,
            groups,
        );
        (o.shift, o.group) = (shift, group);
        o
    }

    /// Assembles the line `start..end` and moves the flow below it.
    #[allow(clippy::too_many_arguments)]
    fn finish_line(
        &mut self,
        cx: &Lines,
        s: &mut Scratch,
        fl: &mut Flow,
        start: u32,
        end: u32,
        how: End,
        l: f32,
        r: f32,
    ) {
        let base = self.t.ifcs[self.t.b(cx.id).aux as usize].text;
        if !s.paragraphs.is_empty() {
            let i = s.paragraphs.partition_point(|p| p.0 <= start);
            s.rtl = s.paragraphs[i.saturating_sub(1)].1;
        }
        let counted = self.trimmed(base, start, end, s).max(start);
        let mut visible = counted;
        // Spaces that are there but have no room of their own.
        let mut hangs = 0.0;
        let justify = {
            let align = match how {
                End::Soft | End::Clamped(true) => cx.align,
                _ => cx.align_last,
            };
            matches!(align, TextAlign::Justify | TextAlign::JustifyAll)
        };
        let text = self.t.text.as_bytes();
        // One ordinary space does not matter.
        let plain = |i: u32| !s.keeps && text.get((base + i) as usize) == Some(&b' ');
        if counted < end && !justify && !(counted + 1 == end && plain(counted)) {
            let ws = self.space_before(end, s);
            let odd = |b: &u8| !matches!(b, b' ' | b'\n');
            let part = text.get((base + counted) as usize..(base + end) as usize);
            if ws == Some(WhiteSpace::PreWrap) || part.is_some_and(|p| p.iter().any(odd)) {
                let i = s.extras.partition_point(|x| x.off < start);
                let extra: f32 = s.extras[i..]
                    .iter()
                    .take_while(|x| x.off < end)
                    .map(|x| x.w)
                    .sum();
                let room = r - l - s.width(start, counted) - extra;
                s.hung = true;
                visible = self.hanging(base, counted, end, room.max(0.0), s);
                // At the end of a paragraph such spaces do count.
                if how == End::Soft || ws != Some(WhiteSpace::PreWrap) {
                    hangs = s.width(counted, visible);
                }
            }
        }
        let cb = Cb { w: cx.cw, h: None };
        s.entries.clear();
        s.groups.clear();
        s.groups.push(Group {
            top: 0.0,
            bottom: 0.0,
            at_bottom: false,
            filled: false,
        });
        fn add(groups: &mut [Group], g: u16, top: f32, bottom: f32) {
            if let Some(g) = groups.get_mut(g as usize) {
                if !g.filled {
                    (g.top, g.bottom, g.filled) = (top, bottom, true);
                } else {
                    g.top = g.top.min(top);
                    g.bottom = g.bottom.max(bottom);
                }
            }
        }
        let root = cx.root;
        if !cx.quirks {
            add(&mut s.groups, 0, -root.font.above, root.font.below);
        }
        if start == 0 && self.t.b(cx.id).has(MARKER) {
            // The line also has room for a marker with a font of its own.
            let marks = &self.t.markers;
            let own = marks.binary_search_by_key(&cx.id, |m| m.id);
            let own = own.map_or(NONE, |i| marks[i].style);
            if own != NONE {
                let f = self.font(own);
                add(&mut s.groups, 0, -f.above, f.below);
            }
        }
        let mut pen = 0.0f32;
        // Boxes that continue from the line above.
        for i in 0..s.open.len() {
            let parent = if i == 0 { root } else { s.open[i - 1] };
            let id = s.open[i].id;
            let mut o = self.open_inline(id, &parent, &mut s.groups, cb, s.lead);
            o.entry = s.entries.len() as u32;
            let mut e = box_entry(&o, pen, false);
            self.trim_box(&mut e, &o, cx.id);
            s.entries.push(e);
            if !s.clones.is_empty() && self.clones(id) {
                let w = self.both_edges(id, cx.cw).0;
                let e = &mut s.entries[o.entry as usize];
                e.b |= STARTS;
                let level = e.level;
                s.entries.push(edge_entry(level, pen, w));
                pen += w;
            }
            if !cx.quirks {
                let (t, b) = (o.shift - o.font.above, o.shift + o.font.below);
                add(&mut s.groups, o.group, t, b);
            }
            s.open[i] = o;
        }
        let (mut solid, mut filled) = (false, false);
        while let Some(&k) = s.items.get(s.next) {
            let past = k.off >= end && !(k.is == Is::Close && k.off == end);
            if past && how != End::Last {
                break;
            }
            let o = s.open.last().copied().unwrap_or(root);
            match k.is {
                Is::Text => {
                    solid = true;
                    let a = k.off.max(start);
                    let z = (k.off + k.len).min(visible);
                    // Spaces that vanish do not make a line high.
                    let kept = |ws| !matches!(ws, WhiteSpace::Normal | WhiteSpace::Nowrap);
                    if cx.quirks && (a < z || kept(self.st(k.id).text.white_space)) {
                        *s.open.last_mut().map_or(&mut filled, |o| &mut o.filled) = true;
                        let (t, b) = (o.shift - o.font.above, o.shift + o.font.below);
                        add(&mut s.groups, o.group, t, b);
                    }
                    if !s.tall.is_empty() && a < z {
                        for t in strays::within(&s.tall, a, z) {
                            let (t, b) = (o.shift - t.above, o.shift + t.below);
                            add(&mut s.groups, o.group, t, b);
                        }
                    }
                    if s.bidi && counted < z {
                        // Spaces at the end follow the direction of the block.
                        let last = Item {
                            level: u8::from(s.rtl),
                            ..k
                        };
                        self.place_text(s, base, &k, &o, a, counted, &mut pen);
                        self.place_text(s, base, &last, &o, a.max(counted), z, &mut pen);
                    } else {
                        self.place_text(s, base, &k, &o, a, z, &mut pen);
                    }
                    if k.off + k.len > end {
                        break;
                    }
                }
                Is::Break => {
                    solid = true;
                    // In quirks mode it makes lines high only if its box has
                    // nothing else there.
                    if !cx.quirks || !s.open.last().map_or(filled, |o| o.filled) {
                        let (t, b) = (o.shift - o.font.above, o.shift + o.font.below);
                        add(&mut s.groups, o.group, t, b);
                    }
                }
                Is::Atom => {
                    solid = true;
                    *s.open.last_mut().map_or(&mut filled, |o| &mut o.filled) = true;
                    let a = s.atoms[k.len as usize];
                    let st = self.st(k.id);
                    let font = self.font(self.t.b(k.id).style);
                    let (shift, group) = vertical(
                        &st.layout.vertical_align,
                        &o,
                        a.base,
                        a.h - a.base,
                        &font,
                        &mut s.groups,
                    );
                    let top = shift - a.base;
                    add(&mut s.groups, group, top, top + a.h);
                    let (dx, dy) = self.relative_offset(k.id, cb);
                    s.entries.push(Entry {
                        part: Part::Atom,
                        level: k.level,
                        group,
                        id: k.id,
                        a: k.len,
                        b: 0,
                        x: pen,
                        w: a.w,
                        y: top,
                        h: a.h,
                        dx: o.dx + dx,
                        dy: o.dy + dy,
                        ..Entry::NEW
                    });
                    pen += a.w;
                }
                Is::Open => {
                    let mut n = self.open_inline(k.id, &o, &mut s.groups, cb, s.lead);
                    n.entry = s.entries.len() as u32;
                    if !cx.quirks || k.w != 0.0 {
                        let (t, b) = (n.shift - n.font.above, n.shift + n.font.below);
                        add(&mut s.groups, n.group, t, b);
                    }
                    let mut e = box_entry(&n, pen, true);
                    self.trim_box(&mut e, &n, cx.id);
                    e.level = k.level;
                    s.entries.push(e);
                    s.open.push(n);
                    if k.w != 0.0 {
                        solid = true;
                        s.entries.push(edge_entry(k.level, pen, k.w));
                        pen += k.w;
                    }
                }
                Is::Close => {
                    if k.w != 0.0 {
                        solid = true;
                        s.entries.push(edge_entry(k.level, pen, k.w));
                        pen += k.w;
                    }
                    s.open.pop();
                    *s.open.last_mut().map_or(&mut filled, |o| &mut o.filled) |= o.filled;
                    let n = s.entries.len() as u32;
                    if let Some(e) = s.entries.get_mut(o.entry as usize) {
                        e.w = pen - e.x;
                        e.a = n;
                        e.b |= ENDS;
                    }
                }
                Is::Abs => s.entries.push(Entry {
                    part: Part::Abs,
                    level: k.level,
                    id: k.id,
                    x: pen,
                    ..Entry::NEW
                }),
                Is::Float => {}
            }
            s.next += 1;
        }
        if s.soft && how == End::Soft {
            let w = self.hyphen(s, base, end);
            let text = s.entries.iter_mut().rfind(|e| e.part == Part::Text);
            if let (Some(e), true) = (text, w > 0.0) {
                e.hyphen = true;
                e.w += w;
                pen += w;
            }
        }
        // The innermost ends first.
        for i in (0..s.open.len()).rev() {
            let o = s.open[i];
            let ends = !s.clones.is_empty() && self.clones(o.id);
            if ends {
                let level = s.entries.last().map_or(0, |e| e.level);
                let w = self.both_edges(o.id, cx.cw).1;
                s.entries.push(edge_entry(level, pen, w));
                pen += w;
            }
            let n = s.entries.len() as u32;
            if let Some(e) = s.entries.get_mut(o.entry as usize) {
                e.w = pen - e.x;
                e.a = n;
                e.b |= if ends { ENDS } else { 0 };
            }
        }
        if !solid && how == End::Last {
            // Only empty inline boxes are left.
            for e in s.entries.iter().filter(|e| e.fresh || e.part == Part::Abs) {
                let b = self.t.m(e.id);
                let block = e.part == Part::Abs && !self.styles[b.style as usize].layout.from_line;
                let x = match (s.rtl, block) {
                    // Where the line would have it, were there more.
                    (rtl, false) if e.part == Part::Abs => alone(cx.align_last, rtl, l, r),
                    (true, false) => r,
                    (false, false) => l,
                    (true, true) => cx.cx + cx.cw,
                    (false, true) => cx.cx,
                };
                (b.x, b.y) = (x - cx.px, fl.y - cx.top);
                if e.part == Part::Box {
                    (b.w, b.h) = (0.0, 0.0);
                }
            }
            return;
        }

        // Vertical extent.
        let (mut above, mut below) = (-s.groups[0].top, s.groups[0].bottom);
        for g in &s.groups[1..] {
            let h = g.bottom - g.top;
            if h > above + below {
                if g.at_bottom {
                    above = h - below;
                } else {
                    below = h - above;
                }
            }
        }
        let height = (above + below).max(0.0);
        s.trimmed = 0.0;
        if !self.t.trims.is_empty() {
            if let Some(trim) = self.t.trims.get(&cx.id).copied() {
                let (over, under) = self.text_edges(root.style);
                let mut cuts = [above - over, below - under];
                if self.t.turns && Turn::inside(self.st(cx.id)) == Turn::LeftRight {
                    cuts.reverse();
                }
                if trim.start && start == 0 {
                    fl.y -= cuts[0];
                }
                if trim.end {
                    s.trimmed = cuts[1];
                }
            }
        }
        let baseline = fl.y + above;
        let group_y = |g: u16, groups: &[Group]| match groups.get(g as usize) {
            Some(g) if g.at_bottom => fl.y + height - g.bottom,
            Some(v) if g > 0 => fl.y - v.top,
            _ => baseline,
        };

        // Horizontal placement.
        let room = r - l;
        let mut spread = justify && room - pen > 0.0;
        if spread && self.st(cx.id).fine().text_justify == TextJustify::None {
            spread = false;
        }
        if s.bidi {
            if spread && self.justify(s, base, room - pen) {
                pen = room;
            }
            let rtl = |id: u32| self.st(id).text.direction == Direction::Rtl;
            reorder(&mut s.entries, rtl);
        }
        let clamped = matches!(how, End::Clamped(_));
        let mut uncut = None;
        if (cx.ellipsis && pen > room + 0.5) || clamped {
            uncut = (!clamped).then_some(pen);
            self.cut(cx, s, base, room, clamped, &mut pen);
        }
        let slack = (room - (pen - hangs)).max(0.0);
        let mut x0 = if s.rtl { l - hangs } else { l };
        let align = match how {
            End::Soft | End::Clamped(true) => cx.align,
            _ => cx.align_last,
        };
        let align = match align {
            TextAlign::Start | TextAlign::Justify | TextAlign::JustifyAll if s.rtl => {
                TextAlign::Right
            }
            TextAlign::End => match s.rtl {
                true => TextAlign::Left,
                false => TextAlign::Right,
            },
            a => a,
        };
        match align {
            // What is too long begins where the line does.
            _ if s.rtl && pen - hangs > room => x0 += room - (pen - hangs),
            TextAlign::Right | TextAlign::LegacyRight => {
                x0 += if s.rtl { room - (pen - hangs) } else { slack }
            }
            TextAlign::Center | TextAlign::LegacyCenter => x0 += slack / 2.0,
            _ => {}
        }
        if spread && !s.bidi && self.justify(s, base, slack) {
            move_apart(&mut s.entries);
        }
        if let Some(all) = uncut {
            let start = x0 - cx.px;
            let (from, to) = match s.rtl {
                true => (start + pen - all, start + pen),
                false => (start, start + all),
            };
            let cut = self.t.cuts.entry(cx.id).or_insert((from, to));
            *cut = (cut.0.min(from), cut.1.max(to));
        }

        // Lines that follow each other to the right still have the upper side of
        // their letters on the right.
        let flips = self.t.turns && Turn::inside(self.st(cx.id)) == Turn::LeftRight;
        let frag_start = s.frags.len() as u32;
        if s.lead {
            let at = (x0, 2.0 * fl.y + height, baseline);
            self.lead_frag(cx, root.font, at, pen, flips, &mut s.frags);
        }
        // Whether there is something on the line before a box.
        let mut begun = false;
        for e in &s.entries {
            begun |= matches!(e.part, Part::Text | Part::Atom);
            let x = x0 + e.x + e.dx - cx.px;
            let mut y = group_y(e.group, &s.groups) + e.y;
            if flips {
                let h = if e.part == Part::Text { 0.0 } else { e.h };
                y = 2.0 * fl.y + height - y - h;
            }
            let y = y + e.dy - cx.top;
            match e.part {
                Part::Text => s.frags.push(Frag {
                    id: e.id,
                    a: base + e.a,
                    b: e.b - e.a,
                    x,
                    y,
                    w: e.w,
                    h: e.extra,
                    kind: FragKind::Text,
                    rtl: e.level % 2 == 1,
                    ellipsis: e.ellipsis,
                    hyphen: e.hyphen,
                }),
                Part::Atom => {
                    let a = s.atoms[e.a as usize];
                    let b = self.t.m(e.id);
                    (b.x, b.y) = (x + a.left, y + a.top);
                    s.frags.push(Frag {
                        id: e.id,
                        a: 0,
                        b: 0,
                        x,
                        y,
                        w: e.w,
                        h: e.h,
                        kind: FragKind::Atom,
                        rtl: false,
                        ellipsis: Dots::No,
                        hyphen: false,
                    });
                }
                Part::Box => {
                    self.place_box(e, x, y, cx.cw, &mut s.frags);
                }
                Part::Abs => {
                    // A block would be on a line of its own.
                    let block = !self.st(e.id).layout.from_line;
                    let x = match (block, s.rtl) {
                        (false, _) => x,
                        (true, true) => cx.cx + cx.cw - cx.px,
                        (true, false) => cx.cx - cx.px,
                    };
                    let below = if block && begun { height } else { 0.0 };
                    let b = self.t.m(e.id);
                    (b.x, b.y) = (x, fl.y + below - cx.top);
                }
                Part::Space | Part::Edge | Part::Skip => {}
            }
        }
        s.lines.push(Line {
            frag_start,
            frag_end: s.frags.len() as u32,
            y: fl.y - cx.top,
            h: height,
        });
        fl.baseline(match flips {
            true => 2.0 * fl.y + height - baseline,
            false => baseline,
        });
        fl.y += height;
        self.count_line(fl.y);
    }

    /// Applies `text-box-trim` to an inline box on a line of block `id`.
    #[inline]
    fn trim_box(&mut self, e: &mut Entry, o: &Open, id: u32) {
        let trim = self.st(o.id).extra().text_box_trim;
        if trim == TextBoxTrim::None {
            return;
        }
        let (over, under) = self.text_edges(o.style);
        let mut sides = [trim != TextBoxTrim::TrimEnd, trim != TextBoxTrim::TrimStart];
        if self.t.turns && Turn::inside(self.st(id)) == Turn::LeftRight {
            sides.reverse();
        }
        let over = if sides[0] { over } else { o.font.ascent };
        let under = if sides[1] { under } else { o.font.descent };
        (e.y, e.h) = (o.shift - over, (over + under).max(0.0));
    }

    /// Sets the area of an inline box and records its background and border.
    fn place_box(&mut self, e: &Entry, x: f32, y: f32, cw: f32, frags: &mut Vec<Frag>) {
        let edges = self.edges(e.id, cw);
        let m = self.margins(e.id, cw);
        let b = *self.t.b(e.id);
        // Pieces of a split box have no edges between them.
        let (no_left, no_right) = match self.is_rtl(e.id) {
            false => (NO_START, NO_END),
            true => (NO_END, NO_START),
        };
        let split = b.has(NO_START | NO_END) && !self.clones(e.id);
        let starts = e.b & STARTS != 0 && !(split && b.has(no_left));
        let ends = e.b & ENDS != 0 && !(split && b.has(no_right));
        let (mut x, mut w) = (x, e.w);
        if starts {
            x += m[3];
            w -= m[3];
        }
        if ends {
            w -= m[1];
        }
        let w = w.max(0.0);
        let (y, h) = (y - edges.top(), e.h + edges.y());
        let k = self.t.m(e.id);
        if e.fresh {
            (k.x, k.y, k.w, k.h) = (x, y, w, h);
        } else {
            let (right, bottom) = ((k.x + k.w).max(x + w), (k.y + k.h).max(y + h));
            (k.x, k.y) = (k.x.min(x), k.y.min(y));
            (k.w, k.h) = (right - k.x, bottom - k.y);
        }
        let st = self.st(e.id);
        // Those that hold absolutely positioned boxes are asked for their ends.
        if !plain(st) || st.layout.position != Position::Static {
            let flags = if starts { 0 } else { NO_START } | if ends { 0 } else { NO_END };
            frags.push(Frag {
                id: e.id,
                a: 0,
                b: u32::from(flags),
                x,
                y,
                w,
                h,
                kind: FragKind::Box,
                rtl: false,
                ellipsis: Dots::No,
                hyphen: false,
            });
        }
    }

    /// Adds the text `a..z` of an item, split at tabs.
    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    fn place_text(
        &self,
        s: &mut Scratch,
        base: u32,
        k: &Item,
        o: &Open,
        mut a: u32,
        z: u32,
        pen: &mut f32,
    ) {
        let text = self.t.text.as_bytes();
        while a < z {
            let tab = |i: &u32| text.get((base + i) as usize) == Some(&b'\t');
            let stop = if s.tabs { (a..z).find(tab) } else { None };
            let stop = stop.unwrap_or(z);
            if stop > a {
                let w = s.width(a, stop);
                s.entries.push(Entry {
                    part: Part::Text,
                    level: k.level,
                    group: o.group,
                    id: k.id,
                    a,
                    b: stop,
                    x: *pen,
                    w,
                    y: o.shift,
                    dx: o.dx,
                    dy: o.dy,
                    ..Entry::NEW
                });
                *pen += w;
            }
            if stop < z {
                let w = s.width(stop, stop + 1);
                s.entries.push(space_entry(k.level, *pen, w));
                *pen += w;
            }
            a = stop + 1;
        }
    }

    /// Cuts a line where what stands for the rest needs room, and marks the text
    /// before it. The entries are where they are seen; from right to left the
    /// left end is cut.
    /// After the last line of several no space is left before it.
    fn cut(
        &mut self,
        cx: &Lines,
        s: &mut Scratch,
        base: u32,
        room: f32,
        clamped: bool,
        pen: &mut f32,
    ) {
        if cx.dots.as_deref() == Some("") {
            return;
        }
        let dots = self.dots(cx);
        let limit = (room - dots).max(0.0);
        let (all, left) = (*pen, s.rtl);
        // Where an entry begins and ends, from the start of the line.
        let span = |e: &Entry| match left {
            true => (all - e.x - e.w, all - e.x),
            false => (e.x, e.x + e.w),
        };
        let shows = |e: &Entry| matches!(e.part, Part::Text | Part::Atom);
        let mut order: Vec<usize> = (0..s.entries.len())
            .filter(|i| shows(&s.entries[*i]))
            .collect();
        if s.bidi {
            order.sort_by(|a, b| {
                let [a, b] = [a, b].map(|i| span(&s.entries[*i]).0);
                a.total_cmp(&b)
            });
        }
        let mut last = None;
        let mut end = 0.0;
        let mut rest = order.len();
        for (at, &i) in order.iter().enumerate() {
            let e = s.entries[i];
            let (from, to) = span(&e);
            if to <= limit + 0.05 {
                (last, end) = (Some(i), to);
                continue;
            }
            rest = at;
            if e.part == Part::Text && from < limit {
                // The part that is read first is not always the one that stays.
                let first = (e.level % 2 == 1) == left;
                let ends = letter_ends(&self.t.text, base, &e);
                let fits = |b: &u32| {
                    let w = if first {
                        s.width(e.a, *b)
                    } else {
                        s.width(*b, e.b)
                    };
                    // As much as for a whole entry, or the last letter that
                    // fits exactly goes by a rounding error.
                    w <= limit + 0.05 - from && ends(b)
                };
                let part = match first {
                    true => (e.a + 1..=e.b).rev().find(fits).map(|b| (e.a, b)),
                    false => (e.a..e.b).find(fits).map(|a| (a, e.b)),
                };
                if let Some((a, mut b)) = part {
                    let spaces = self.st(e.id).text.white_space;
                    if clamped && first && !matches!(spaces, WhiteSpace::Pre | WhiteSpace::PreWrap)
                    {
                        let text = &self.t.text[(base + a) as usize..(base + b) as usize];
                        b = a + text.trim_end_matches(' ').len() as u32;
                    }
                    let w = s.width(a, b);
                    let e = &mut s.entries[i];
                    (e.a, e.b, e.w) = (a, b, w);
                    if left {
                        e.x = all - from - w;
                    }
                    (last, end) = (Some(i), from + w);
                    rest += 1;
                }
            }
            break;
        }
        if let (false, None, Some(&i)) = (clamped, last, order.first()) {
            // What is first in a line is never left out for that.
            let e = s.entries[i];
            let from = span(&e).0;
            let ends = letter_ends(&self.t.text, base, &e);
            let (a, b) = match (e.part, (e.level % 2 == 1) == left) {
                (Part::Text, true) => {
                    let mut to = (e.a + 1..e.b).filter(ends);
                    (e.a, to.find(|b| s.width(e.a, *b) > 0.0).unwrap_or(e.b))
                }
                (Part::Text, false) => {
                    let mut to = (e.a + 1..e.b).rev().filter(ends);
                    (to.find(|a| s.width(*a, e.b) > 0.0).unwrap_or(e.a), e.b)
                }
                _ => (e.a, e.b),
            };
            let w = match e.part {
                Part::Text => s.width(a, b),
                _ => e.w,
            };
            let e = &mut s.entries[i];
            (e.a, e.b, e.w) = (a, b, w);
            if left {
                e.x = all - from - w;
            }
            (last, end, rest) = (Some(i), from + w, 1);
        }
        for i in &order[rest..] {
            self.skip(&mut s.entries[*i..*i + 1]);
        }
        let mark = if left { Dots::Left } else { Dots::Right };
        // It has the looks of the block, not of boxes inside.
        let plain = |e: &Entry| e.part == Part::Text && self.t.b(e.id).parent == cx.id;
        let id = match last.filter(|i| plain(&s.entries[*i])) {
            Some(i) => {
                s.entries[i].ellipsis = mark;
                s.entries[i].id
            }
            None => {
                s.entries.push(Entry {
                    part: Part::Text,
                    ellipsis: mark,
                    id: cx.id,
                    x: if left { all - end } else { end },
                    ..Entry::NEW
                });
                cx.id
            }
        };
        match &cx.dots {
            Some(d) => drop(self.t.dots.insert(id, d.clone())),
            None if self.t.dots.is_empty() => {}
            None => drop(self.t.dots.remove(&id)),
        }
        *pen = end + dots;
        for e in &mut s.entries {
            if left {
                e.x -= all - *pen;
            }
            if e.part == Part::Box {
                let to = (e.x + e.w).min(*pen);
                e.x = if left { e.x.max(0.0) } else { e.x };
                e.w = (to - e.x).max(0.0);
            }
        }
    }

    /// Leaves out text and boxes that were cut off.
    fn skip(&mut self, entries: &mut [Entry]) {
        for e in entries {
            if e.part == Part::Atom {
                // It may have had a place before.
                let b = self.t.m(e.id);
                (b.x, b.y) = (0.0, 0.0);
            }
            if matches!(e.part, Part::Text | Part::Atom) {
                e.part = Part::Skip;
            }
        }
    }

    /// Spreads `slack` over the spaces and wide characters of a line, if there
    /// are any. Only the widths of the texts change.
    fn justify(&self, s: &mut Scratch, base: u32, slack: f32) -> bool {
        let text = &self.t.text;
        let spaces = |e: &Entry| {
            let part = text.get((base + e.a) as usize..(base + e.b) as usize);
            part.map_or(0, |t| match e.level % 2 {
                0 => crate::words::gaps(t, 0, t.len()),
                _ => t.bytes().filter(|b| *b == b' ').count(),
            })
        };
        let texts = |e: &&Entry| e.part == Part::Text;
        let total: usize = s.entries.iter().filter(texts).map(spaces).sum();
        if total == 0 {
            return false;
        }
        let each = slack / total as f32;
        for e in s.entries.iter_mut().filter(|e| e.part == Part::Text) {
            // Texts have no use for a height.
            e.h = spaces(e) as f32 * each;
            e.w += e.h;
            e.extra = each;
        }
        true
    }
}

/// Places the content of a line again after its texts became wider.
fn move_apart(entries: &mut [Entry]) {
    let mut moved = 0.0;
    // Boxes end where the entry after their last one starts.
    for i in 0..entries.len() {
        entries[i].x += moved;
        if entries[i].part == Part::Text {
            moved += entries[i].h;
        }
    }
    for i in 0..entries.len() {
        let e = entries[i];
        if e.part == Part::Box {
            let end = entries[i + 1..(e.a as usize).max(i + 1)]
                .iter()
                .map(|k| k.x + k.w)
                .fold(e.x, f32::max);
            entries[i].w = end - e.x;
        }
    }
}

impl Entry {
    const NEW: Entry = Entry {
        part: Part::Space,
        level: 0,
        ellipsis: Dots::No,
        hyphen: false,
        fresh: false,
        group: 0,
        id: 0,
        a: 0,
        b: 0,
        x: 0.0,
        w: 0.0,
        y: 0.0,
        h: 0.0,
        dx: 0.0,
        dy: 0.0,
        extra: 0.0,
    };
}

/// Where a line between `l` and `r` begins that has nothing on it.
pub(crate) fn alone(align: TextAlign, rtl: bool, l: f32, r: f32) -> f32 {
    match align {
        TextAlign::Center | TextAlign::LegacyCenter => (l + r) / 2.0,
        TextAlign::Left | TextAlign::LegacyLeft => l,
        TextAlign::Right | TextAlign::LegacyRight => r,
        TextAlign::End if rtl => l,
        TextAlign::End => r,
        _ if rtl => r,
        _ => l,
    }
}

/// Alignment of lines at the end of a paragraph.
fn align_last(st: &ComputedStyle) -> TextAlign {
    match (st.fine().text_align_last, st.text.text_align) {
        (TextAlignLast::Auto | TextAlignLast::MatchParent, TextAlign::Justify) => TextAlign::Start,
        (TextAlignLast::Auto | TextAlignLast::MatchParent, a) => a,
        (TextAlignLast::Start, _) => TextAlign::Start,
        (TextAlignLast::End, _) => TextAlign::End,
        (TextAlignLast::Left, _) => TextAlign::Left,
        (TextAlignLast::Right, _) => TextAlign::Right,
        (TextAlignLast::Center, _) => TextAlign::Center,
        (TextAlignLast::Justify, _) => TextAlign::Justify,
    }
}

/// Whether an inline box has nothing to paint itself.
pub fn plain(st: &ComputedStyle) -> bool {
    let v = &st.visual;
    !crate::border_image::has(st)
        && v.background_color == Color::TRANSPARENT
        && v.background_image.is_empty()
        && v.border_top_width == 0.0
        && v.border_right_width == 0.0
        && v.border_bottom_width == 0.0
        && v.border_left_width == 0.0
        && st.rare.box_shadow.is_empty()
        && (st.rare.outline_width == 0.0 || st.rare.outline_style == BorderStyle::None)
}

fn box_entry(o: &Open, x: f32, fresh: bool) -> Entry {
    Entry {
        part: Part::Box,
        fresh,
        group: o.group,
        id: o.id,
        b: if fresh { STARTS } else { 0 },
        x,
        y: o.shift - o.font.ascent,
        h: o.font.ascent + o.font.descent,
        dx: o.dx,
        dy: o.dy,
        ..Entry::NEW
    }
}

fn edge_entry(level: u8, x: f32, w: f32) -> Entry {
    Entry {
        part: Part::Edge,
        ..space_entry(level, x, w)
    }
}

fn space_entry(level: u8, x: f32, w: f32) -> Entry {
    Entry {
        level,
        x,
        w,
        ..Entry::NEW
    }
}

/// Sums the extras that belong to a piece ending at `q`: opening edges before
/// it and closing edges up to and including it.
fn take_extras(extras: &[Extra], at: &mut usize, q: u32, last: bool) -> (f32, f32) {
    let (mut w, mut give) = (0.0, 0.0);
    while let Some(e) = extras.get(*at) {
        if !last && (e.off > q || (e.off == q && !e.close)) {
            break;
        }
        w += e.w;
        give += e.give;
        *at += 1;
    }
    (w, give)
}

/// Baseline shift and alignment group for `vertical-align` of a box that
/// reaches `above` and `below` its own baseline.
fn vertical(
    v: &VerticalAlign,
    parent: &Open,
    above: f32,
    below: f32,
    font: &FontInfo,
    groups: &mut Vec<Group>,
) -> (f32, u16) {
    let p = &parent.font;
    let shift = match v {
        VerticalAlign::Baseline => parent.shift,
        VerticalAlign::Sub => parent.shift + (p.size * 0.2).round(),
        VerticalAlign::Super => parent.shift - (p.size * 0.34).round(),
        VerticalAlign::Middle => {
            // The middle of the box at half an x-height above the baseline.
            parent.shift - p.x_height / 2.0 + (above - below) / 2.0
        }
        VerticalAlign::TextTop => parent.shift - p.ascent + above,
        VerticalAlign::TextBottom => parent.shift + p.descent - below,
        VerticalAlign::Length(l) => parent.shift - finite(l.resolve(font.line_height())),
        VerticalAlign::Top | VerticalAlign::Bottom => {
            if groups.len() < usize::from(u16::MAX) {
                groups.push(Group {
                    top: 0.0,
                    bottom: 0.0,
                    at_bottom: *v == VerticalAlign::Bottom,
                    filled: false,
                });
            }
            return (0.0, (groups.len() - 1) as u16);
        }
    };
    (shift, parent.group)
}

/// Puts the pieces of a line into visual order. Boxes whose content is not
/// together any more become several pieces, and their edges are at the outer
/// ends of those (CSS 2.2 section 8.6).
fn reorder(entries: &mut Vec<Entry>, rtl: impl Fn(u32) -> bool) {
    let count = entries.len();
    // The box around each entry, and the edges of boxes: left and right.
    let mut around = vec![NONE; count];
    let mut edges = vec![(0.0f32, 0.0f32); count];
    let mut empty = vec![false; count];
    let mut open: Vec<usize> = Vec::new();
    let mut boxes = false;
    for i in 0..count {
        while open.last().is_some_and(|b| entries[*b].a as usize <= i) {
            open.pop();
        }
        around[i] = open.last().map_or(NONE, |b| *b as u32);
        match entries[i].part {
            Part::Box => {
                boxes = true;
                empty[i] = true;
                open.push(i);
            }
            Part::Edge => {
                if let Some(&b) = open.last() {
                    let first = i == b + 1 && entries[b].b & STARTS != 0 && edges[b] == (0.0, 0.0);
                    match first != rtl(entries[b].id) {
                        true => edges[b].0 = entries[i].w,
                        false => edges[b].1 = entries[i].w,
                    }
                }
            }
            Part::Text | Part::Space | Part::Atom => {
                open.iter().for_each(|b| empty[*b] = false);
            }
            _ => {}
        }
    }
    // A box without content stands for itself.
    let inside_empty = |i: usize| around[i] != NONE && empty[around[i] as usize];
    let at: Vec<usize> = (0..count)
        .filter(|&i| match entries[i].part {
            Part::Text | Part::Space | Part::Atom | Part::Abs => true,
            Part::Box => empty[i] && !inside_empty(i),
            _ => false,
        })
        .collect();
    let levels: Vec<u8> = at.iter().map(|&i| entries[i].level).collect();
    let order = visual_order(&levels);
    let mut x = 0.0;
    if !boxes {
        for v in order {
            let e = &mut entries[at[v]];
            e.x = x;
            x += e.w;
        }
        return;
    }
    let chain = |i: usize, out: &mut Vec<u32>| {
        out.clear();
        let mut b = around[i];
        while b != NONE {
            out.push(b);
            b = around[b as usize];
        }
        out.reverse();
    };
    // How many pieces each box has.
    let (mut now, mut next): (Vec<u32>, Vec<u32>) = (Vec::new(), Vec::new());
    let mut pieces = vec![0u32; count];
    let shared = |a: &[u32], b: &[u32]| a.iter().zip(b).take_while(|(a, b)| a == b).count();
    for v in &order {
        if entries[at[*v]].part == Part::Abs {
            continue;
        }
        chain(at[*v], &mut next);
        let same = shared(&now, &next);
        next[same..].iter().for_each(|b| pieces[*b as usize] += 1);
        std::mem::swap(&mut now, &mut next);
    }
    // Pieces: the box, left and right end, and the edges they have.
    let mut done: Vec<(u32, f32, f32, u32)> = Vec::new();
    // Indices in `done` of those that are open.
    let mut open: Vec<usize> = Vec::new();
    let mut seen = vec![0u32; count];
    let flags = |b: usize| match rtl(entries[b].id) {
        false => entries[b].b,
        true => (entries[b].b & STARTS) / 2 | (entries[b].b & ENDS) * 2,
    };
    let mut close = |done: &mut Vec<(u32, f32, f32, u32)>, k: usize, x: &mut f32| {
        let p = &mut done[k];
        let b = p.0 as usize;
        seen[b] += 1;
        if seen[b] == pieces[b] {
            *x += edges[b].1;
            p.3 |= flags(b) & ENDS;
        }
        p.2 = *x;
    };
    let mut begun = vec![false; count];
    let mut placed = vec![0.0f32; count];
    now.clear();
    for v in order {
        let i = at[v];
        if entries[i].part == Part::Abs {
            placed[i] = x;
            continue;
        }
        chain(i, &mut next);
        let same = shared(&now, &next);
        while open.len() > same {
            if let Some(k) = open.pop() {
                close(&mut done, k, &mut x);
            }
        }
        for &b in &next[same..] {
            let b = b as usize;
            let mut p = (b as u32, x, x, 0);
            if !std::mem::replace(&mut begun[b], true) {
                x += edges[b].0;
                p.3 = flags(b) & STARTS;
            }
            open.push(done.len());
            done.push(p);
        }
        std::mem::swap(&mut now, &mut next);
        placed[i] = x;
        if entries[i].part == Part::Box {
            // It and the boxes inside have nothing but edges.
            let end = (entries[i].a as usize).max(i + 1).min(count);
            let inner = (i..end).filter(|k| entries[*k].part == Part::Box);
            for k in inner {
                placed[k] = x;
                x += edges[k].0;
            }
            let inner = (i..end).rev().filter(|k| entries[*k].part == Part::Box);
            for k in inner {
                x += edges[k].1;
                done.push((k as u32, placed[k], x, flags(k)));
            }
        } else {
            x += entries[i].w;
        }
    }
    while let Some(k) = open.pop() {
        close(&mut done, k, &mut x);
    }
    done.sort_by_key(|p| p.0);
    let mut out = Vec::with_capacity(count + 4);
    let mut p = 0;
    for (i, e) in entries.iter().enumerate() {
        if e.part != Part::Box {
            out.push(Entry { x: placed[i], ..*e });
            continue;
        }
        let mut fresh = e.fresh;
        while let Some(&(b, l, r, edges)) = done.get(p).filter(|d| d.0 as usize <= i) {
            p += 1;
            if b as usize == i {
                let (a, b) = (0, edges);
                out.push(Entry {
                    fresh,
                    a,
                    b,
                    x: l,
                    w: r - l,
                    ..*e
                });
                fresh = false;
            }
        }
    }
    *entries = out;
}

/// Whether a line may be cut at an offset of an item's text: not inside what a
/// reader takes for one letter (a grapheme cluster).
fn letter_ends<'t>(text: &'t str, base: u32, e: &Entry) -> impl Fn(&u32) -> bool + 't {
    let start = (base + e.a) as usize;
    let text = text.get(start..(base + e.b) as usize).unwrap_or("");
    let a = e.a;
    move |b: &u32| lean_paint::is_letter_end(text, b.saturating_sub(a) as usize)
}

/// What stands for the rest of a line has no lines itself: white space and line
/// breaks of all kinds are one space, as in a text that wraps. Between Chinese or
/// Japanese characters a break is nothing (CSS Text 3, section 4.1.3).
fn in_one_line(s: &ThinStr) -> ThinStr {
    let breaks = |c: char| matches!(c, '\t'..='\r' | ' ' | '\u{85}' | '\u{2028}' | '\u{2029}');
    let odd = |c: char| c != ' ' && breaks(c);
    if !s.contains(odd) && !s.contains("  ") {
        return s.clone();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = &**s;
    while let Some(at) = rest.find(breaks) {
        let (before, from) = rest.split_at(at);
        out.push_str(before);
        rest = from.trim_start_matches(breaks);
        let gap = &from[..from.len() - rest.len()];
        let ends = |c: Option<char>| c.is_some_and(crate::words::is_wide);
        let nothing = gap.contains(|c| odd(c) && c != '\t') && ends(out.chars().next_back()) && ends(rest.chars().next());
        if !nothing {
            out.push(' ');
        }
    }
    out.push_str(rest);
    out.as_str().into()
}
