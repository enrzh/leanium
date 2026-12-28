//! Text widths, word by word.
//!
//! Most words of a page occur many times, whole paragraphs do not. So
//! left-to-right text is shaped one word at a time, and the widths up to each
//! byte of a word are kept. The only thing that crosses a space is kerning
//! with it: that is measured once per letter.

use std::collections::HashMap;

use lean_paint::{FontContext, ShapedRun};
use lean_sys::PageVec;

use crate::strays::{self, Stray};
use crate::text::{hash, TextCache};
use crate::turn::Letters;

/// Bytes of words kept; when full, the table starts over. Each byte costs
/// five.
const BYTES: usize = 160 << 10;
const EMPTY: u32 = u32::MAX;

#[derive(Clone, Copy)]
struct Word {
    hash: u32,
    info: u32,
    at: u32,
    len: u32,
}

/// Prefix sums of words, addressed by open hashing.
#[derive(Default)]
pub struct Words {
    slots: PageVec<u32>,
    words: PageVec<Word>,
    bytes: PageVec<u8>,
    /// `sums[at + i]` is the width of a word up to and including byte `i`.
    sums: PageVec<f32>,
    /// Text in other fonts than the first one, by the same places.
    strays: Vec<Stray>,
}

impl Words {
    /// The word's range in `sums`, or the slot to put it into.
    #[inline(always)]
    fn find(&self, info: u32, hash: u32, word: &[u8]) -> Result<(usize, usize), usize> {
        let mask = self.slots.len() - 1;
        let mut i = hash as usize & mask;
        loop {
            let Some(w) = self.words.get(self.slots[i] as usize) else {
                return Err(i);
            };
            let (at, len) = (w.at as usize, w.len as usize);
            if w.hash == hash && w.info == info && self.bytes[at..at + len] == *word {
                return Ok((at, at + len));
            }
            i = (i + 1) & mask;
        }
    }

    /// Makes room for one more word.
    #[inline(always)]
    fn reserve(&mut self, bytes: usize) {
        let full = self.bytes.len() + bytes > BYTES && !self.words.is_empty();
        if full || self.words.len() * 2 >= self.slots.len() {
            self.make_room(full);
        }
    }

    #[cold]
    fn make_room(&mut self, full: bool) {
        if full {
            self.words.clear();
            self.bytes.clear();
            self.sums.clear();
            self.strays.clear();
            self.slots.fill(EMPTY);
        }
        if self.words.len() * 2 < self.slots.len() {
            return;
        }
        let size = (self.slots.len() * 2).max(256);
        self.slots.clear();
        self.slots.resize(size, EMPTY);
        for (n, w) in self.words.iter().enumerate() {
            let mut i = w.hash as usize & (size - 1);
            while self.slots[i] != EMPTY {
                i = (i + 1) & (size - 1);
            }
            self.slots[i] = n as u32;
        }
    }

    pub fn memory(&self) -> usize {
        self.slots.bytes()
            + self.words.bytes()
            + self.bytes.bytes()
            + self.sums.bytes()
            + self.strays.capacity() * size_of::<Stray>()
    }
}

/// How the space character behaves next to others.
pub struct Joins {
    /// Its width.
    gap: f32,
    /// Widths of digits; `None` if pairs do not explain longer numbers.
    digits: Option<Box<Digits>>,
    /// Kerning of ASCII characters before and after a space; NaN is unknown.
    ascii: [[f32; 128]; 2],
    other: HashMap<(char, bool), f32>,
}

/// Numbers are mostly different from each other, but made of the same pairs.
struct Digits {
    /// Alone; NaN is unknown.
    one: [f32; 10],
    /// How much a pair changes the width of its first and second digit.
    pair: [[(f32, f32); 10]; 10],
    /// Numbers still to compare with the real thing.
    checks: u32,
}

fn total(runs: &[ShapedRun]) -> f32 {
    runs.iter().map(|r| r.advance).sum()
}

impl TextCache {
    fn new_joins(&self, info: u32, fonts: &FontContext) -> Joins {
        let mut ascii = [[f32::NAN; 128]; 2];
        for row in &mut ascii {
            (row[0], row[b' ' as usize]) = (0.0, 0.0);
        }
        Joins {
            gap: total(&self.shape_now(info, false, " ", fonts)),
            // Features may change digits depending on more than the next one.
            digits: (!self.has_features(info)).then(|| {
                Box::new(Digits {
                    one: [f32::NAN; 10],
                    pair: [[(f32::NAN, 0.0); 10]; 10],
                    checks: 8,
                })
            }),
            ascii,
            other: HashMap::new(),
        }
    }

    /// Appends the prefix sums of a number put together from pairs of digits,
    /// starting at `x`.
    fn number(
        &mut self,
        info: u32,
        word: &str,
        x: f64,
        sums: &mut Vec<f64>,
        fonts: &FontContext,
    ) -> bool {
        // Taken out, since shaping needs the cache.
        let Some(mut t) = self.joins(info, fonts).digits.take() else {
            return false;
        };
        let start = sums.len();
        let origin = x;
        let (mut ok, mut x, mut carry) = (true, x, 0.0);
        let digits = word.as_bytes();
        for (i, c) in digits.iter().enumerate() {
            let a = usize::from(c - b'0');
            if t.one[a].is_nan() {
                let runs = self.shape_now(info, false, &word[i..=i], fonts);
                t.one[a] = total(&runs);
                // Digits of another font may need higher lines; words know that.
                let mut others = Vec::new();
                self.faces.note(info, &runs, 0, &mut others, fonts);
                if !others.is_empty() {
                    ok = false;
                    break;
                }
            }
            let mut w = t.one[a] + carry;
            carry = 0.0;
            if let Some(c) = digits.get(i + 1) {
                let b = usize::from(c - b'0');
                if t.pair[a][b].0.is_nan() {
                    let runs = self.shape_now(info, false, &word[i..i + 2], fonts);
                    let next = total(&self.shape_now(info, false, &word[i + 1..i + 2], fonts));
                    t.pair[a][b] = match runs.first().map(|r| &r.glyphs[..]) {
                        Some([g, h]) => (g.x_advance - t.one[a], h.x_advance - next),
                        _ => {
                            ok = false;
                            break;
                        }
                    };
                }
                w += t.pair[a][b].0;
                carry = t.pair[a][b].1;
            }
            x += f64::from(w);
            sums.push(x);
        }
        if ok && t.checks > 0 && digits.len() > 2 {
            t.checks -= 1;
            let mut real = PageVec::new();
            let runs = self.shape_now(info, false, word, fonts);
            prefix_sums(&runs, word.len(), &mut real);
            let same = |(a, b): (&f64, &f32)| (a - origin - f64::from(*b)).abs() < 0.01;
            ok = sums[start..].iter().zip(&real).all(same);
        }
        if ok {
            self.joins(info, fonts).digits = Some(t);
        } else {
            sums.truncate(start);
        }
        ok
    }

    fn joins(&mut self, info: u32, fonts: &FontContext) -> &mut Joins {
        let i = info as usize;
        if self.joins.len() <= i {
            self.joins.resize_with(i + 1, || None);
        }
        let j = self.joins[i].take();
        let j = j.unwrap_or_else(|| Box::new(self.new_joins(info, fonts)));
        self.joins[i].insert(j)
    }

    /// Kerning between a character and a space after (or before) it.
    fn kern(&mut self, info: u32, c: char, before: bool, fonts: &FontContext) -> f32 {
        let j = self.joins(info, fonts);
        let known = match c.is_ascii() {
            true => Some(j.ascii[usize::from(before)][c as usize]).filter(|v| !v.is_nan()),
            false => j.other.get(&(c, before)).copied(),
        };
        if let Some(v) = known {
            return v;
        }
        let gap = j.gap;
        // The same standalone letter is needed on both sides of a
        // space. Keep it in the bounded shape cache, with the full key.
        let mut bytes = [b' '; 5];
        let start = usize::from(before);
        let len = c.encode_utf8(&mut bytes[start..]).len();
        let pair = std::str::from_utf8(&bytes[..=len]).unwrap_or("");
        let alone = pair.trim_matches(' ');
        let v = total(&self.shape_now(info, false, pair, fonts))
            - total(&self.shape(info, false, alone, fonts))
            - gap;
        // Rounding noise is no kerning.
        let v = if v.abs() < 1e-3 || !v.is_finite() {
            0.0
        } else {
            v
        };
        let j = self.joins(info, fonts);
        if c.is_ascii() {
            j.ascii[usize::from(before)][c as usize] = v;
        } else {
            j.other.insert((c, before), v);
        }
        v
    }

    /// The width of a space between two words of the same text.
    pub fn gap(
        &mut self,
        info: u32,
        before: Option<char>,
        after: Option<char>,
        fonts: &FontContext,
    ) -> f32 {
        // NUL stands for nothing.
        let ascii = |c: Option<char>| c.map_or(Some(0), |c| c.is_ascii().then_some(c as usize));
        if let (Some(Some(j)), Some(a), Some(z)) =
            (self.joins.get(info as usize), ascii(before), ascii(after))
        {
            let w = j.gap + j.ascii[0][a] + j.ascii[1][z];
            if !w.is_nan() {
                return w;
            }
        }
        let mut w = self.joins(info, fonts).gap;
        if let Some(c) = before.filter(|c| *c != ' ') {
            w += self.kern(info, c, false, fonts);
        }
        if let Some(c) = after.filter(|c| *c != ' ') {
            w += self.kern(info, c, true, fonts);
        }
        w
    }

    /// Appends the width of `text` up to the end of each byte to `sums`,
    /// starting from the last value there. Bytes inside a cluster repeat its
    /// start, which marks them as places where the text cannot be cut. Tabs
    /// and line feeds have no width; returns whether there are any.
    pub fn widths(
        &mut self,
        info: u32,
        text: &str,
        sums: &mut Vec<f64>,
        fonts: &FontContext,
    ) -> bool {
        if self.letters(info) == Letters::Combined {
            let x = sums.last().copied().unwrap_or(0.0);
            let wide = total(&self.shape_now(info, false, text, fonts));
            sums.resize(sums.len() + text.len(), x);
            if let Some(last) = sums.last_mut() {
                *last = x + f64::from(wide);
            }
            return false;
        }
        let mut tabs = false;
        let bytes = text.as_bytes();
        sums.reserve(bytes.len());
        let splits = |b: u8| matches!(b, b' ' | b'\t' | b'\n');
        let mut x = sums.last().copied().unwrap_or(0.0);
        let mut i = 0;
        while i < bytes.len() {
            if splits(bytes[i]) {
                if bytes[i] == b' ' {
                    // ASCII on this side, so these are character boundaries.
                    let char_at = |at: usize, last: bool| {
                        let c = match *bytes.get(at)? {
                            b if b.is_ascii() => char::from(b),
                            _ if last => text.get(..=at)?.chars().next_back()?,
                            _ => text.get(at..)?.chars().next()?,
                        };
                        (!matches!(c, '\t' | '\n')).then_some(c)
                    };
                    let (a, z) = (char_at(i.wrapping_sub(1), true), char_at(i + 1, false));
                    x += f64::from(self.gap(info, a, z, fonts));
                } else {
                    tabs = true;
                }
                sums.push(x);
                i += 1;
                continue;
            }
            let start = i;
            while i < bytes.len() && (bytes[i] > b' ' || !splits(bytes[i])) {
                i += 1;
            }
            let word = text.get(start..i).unwrap_or("");
            let digits = word.len() > 1 && word.bytes().all(|b| b.is_ascii_digit());
            if digits && self.number(info, word, x, sums, fonts) {
                x = sums.last().copied().unwrap_or(x);
                continue;
            }
            let (a, z) = self.word(info, word, fonts);
            if !self.words.strays.is_empty() {
                let at = sums.len().saturating_sub(1);
                strays::copy(&self.words.strays, (a, z), at, &mut self.found);
            }
            sums.extend(self.words.sums[a..z].iter().map(|v| x + f64::from(*v)));
            x = sums.last().copied().unwrap_or(x);
        }
        tabs
    }

    /// The range of a word's prefix sums.
    fn word(&mut self, info: u32, word: &str, fonts: &FontContext) -> (usize, usize) {
        let h = hash(info, false, word);
        let h = (h ^ (h >> 32)) as u32;
        self.words.reserve(word.len());
        let slot = match self.words.find(info, h, word.as_bytes()) {
            Ok(range) => return range,
            Err(slot) => slot,
        };
        let runs = self.shape_now(info, false, word, fonts);
        let t = &mut self.words;
        let at = t.bytes.len();
        t.slots[slot] = t.words.len() as u32;
        t.words.push(Word {
            hash: h,
            info,
            at: at as u32,
            len: word.len() as u32,
        });
        t.bytes.extend_from_slice(word.as_bytes());
        prefix_sums(&runs, word.len(), &mut t.sums);
        self.faces.note(info, &runs, at, &mut t.strays, fonts);
        (at, at + word.len())
    }
}

/// Appends the width up to the end of each byte, from zero.
fn prefix_sums(runs: &[ShapedRun], len: usize, sums: &mut PageVec<f32>) {
    let off = sums.len();
    sums.resize(off + len, f32::NAN);
    // The width before byte `i` is stored at `i - 1`.
    let mut set = |i: usize, v: f32| {
        if let Some(s) = i.checked_sub(1).and_then(|i| sums.get_mut(off + i)) {
            *s = v;
        }
    };
    let mut x = 0.0;
    for run in runs {
        let n = run.glyphs.len();
        let glyph = |i: usize| match run.is_rtl() {
            true => &run.glyphs[n - 1 - i],
            false => &run.glyphs[i],
        };
        let mut i = 0;
        while i < n {
            let start = glyph(i).cluster as usize;
            let mut w = 0.0;
            while i < n && glyph(i).cluster as usize == start {
                w += glyph(i).x_advance;
                i += 1;
            }
            let stop = if i < n {
                glyph(i).cluster as usize
            } else {
                run.text_range.end
            };
            for b in start + 1..stop {
                set(b, x);
            }
            x += w;
            set(stop, x);
        }
    }
    // Without a usable font there are no runs.
    let mut last = 0.0;
    for v in &mut sums[off..] {
        if v.is_nan() {
            *v = last;
        }
        last = *v;
    }
}

/// Whether justified lines are spread between a character and the next one, as
/// in Chinese and Japanese; Korean has spaces.
pub fn is_wide(c: char) -> bool {
    matches!(u32::from(c),
        0x2E80..=0x312F | 0x3190..=0x9FFF | 0xA000..=0xA4CF | 0xF900..=0xFAFF
        | 0xFE30..=0xFE4F | 0xFF00..=0xFF64 | 0x20000..=0x3FFFF)
}

/// Whether it belongs to the character before it.
fn is_mark(c: char) -> bool {
    matches!(u32::from(c), 0x3099 | 0x309A | 0xFE00..=0xFE0F | 0xE0100..=0xE01EF)
}

/// How many places between `from` and `to` in a piece of a line get a share of
/// the free room when it is justified: every space, and the end of every wide
/// character that another one follows.
pub fn gaps(text: &str, from: usize, to: usize) -> usize {
    let Some(part) = text.get(from..to) else {
        return 0;
    };
    if part.is_ascii() {
        return part.bytes().filter(|b| *b == b' ').count();
    }
    let mut n = 0;
    let mut before: Option<char> = None;
    let next = text[to..].chars().next();
    for c in part.chars().map(Some).chain([next]) {
        let ends = c.is_some_and(|c| !is_mark(c));
        n += usize::from(match before {
            Some(' ') => true,
            Some(b) => ends && (is_wide(b) || is_mark(b)),
            None => false,
        });
        before = c;
    }
    n
}

/// Where the first piece of a word ends that has nothing to spread inside.
pub fn until_gap(text: &str, from: usize, to: usize) -> usize {
    if text[from..to].is_ascii() {
        return to;
    }
    let mut all = text[from..to].char_indices();
    let end = all.find_map(|(i, c)| {
        let (at, end) = (from + i, from + i + c.len_utf8());
        (gaps(text, at, end) > 0).then_some(end)
    });
    end.unwrap_or(to)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lean_style::ComputedStyle;
    use std::rc::Rc;

    #[test]
    fn both_sides_of_a_gap_share_the_single_letter() {
        let fonts = crate::tests::fonts();
        let styles = [Rc::new(ComputedStyle::default())];
        let mut cache = TextCache::new(1);
        let info = cache.index(0, &styles, &fonts);
        cache.joins(info, &fonts);
        let runs = &crate::tests::SHAPES;
        runs.set(0);
        for before in [true, false, true, false] {
            cache.kern(info, 'a', before, &fonts);
        }
        assert_eq!(runs.get(), 3); // " a", "a", "a "
    }

    /// Word by word gives the same widths as the text in one piece.
    #[test]
    fn words_add_up() {
        let fonts = FontContext::new();
        for (family, spacing) in [
            (lean_style::FontFamily::Serif, 0.0),
            (lean_style::FontFamily::SansSerif, 0.0),
            (lean_style::FontFamily::Named("Helvetica".into()), 0.0),
            (lean_style::FontFamily::Monospace, 1.5),
        ] {
            let mut st = ComputedStyle::default();
            let t = Rc::make_mut(&mut st.text);
            t.font_family = vec![family].into();
            t.letter_spacing = spacing;
            t.word_spacing = spacing * 2.0;
            let styles = [Rc::new(st)];
            let mut cache = TextCache::new(1);
            let info = cache.index(0, &styles, &fonts);
            for text in [
                "To Paris. We are AWAY, Yes! office fifth",
                " 12345 1.5 0 (7)  two spaces ",
                "1118 74 27711 900 17",
                "caf\u{e9} na\u{ef}ve \u{65e5}\u{672c} \u{201c}Y\u{201d} T\u{e4}ter",
                "",
                " ",
            ] {
                let mut sums = vec![2.0];
                cache.widths(info, text, &mut sums, &fonts);
                assert_eq!(sums.len(), text.len() + 1);
                assert!(sums.is_sorted(), "{text}: {sums:?}");
                let whole = total(&cache.shape_now(info, false, text, &fonts));
                let got = (sums[text.len()] - 2.0) as f32;
                assert!((got - whole).abs() < 0.05, "{text}: {got} and {whole}");
            }
        }
    }

    #[test]
    fn the_table_starts_over_when_full() {
        let fonts = FontContext::new();
        let styles = [Rc::new(ComputedStyle::default())];
        let mut cache = TextCache::new(1);
        let info = cache.index(0, &styles, &fonts);
        let mut sums = vec![0.0];
        for i in 0..40_000 {
            sums.truncate(1);
            cache.widths(info, &format!("w{i} again"), &mut sums, &fonts);
        }
        assert!(cache.words.memory() < 3 << 20, "{}", cache.words.memory());
        let long = "x".repeat(BYTES * 2);
        cache.widths(info, &long, &mut sums, &fonts);
        cache.widths(info, "again", &mut sums, &fonts);
        assert!(sums.is_sorted());
    }
}
