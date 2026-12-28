//! The fonts of `FontFace`: script names a file or brings its bytes, and shows it.
//!
//! What is written by script is read as one `@font-face` rule. Its file goes through the same
//! checks, limits and decoder as those of style sheets. A font that is shown becomes a rule of a
//! sheet behind all others, with a URL that only this module knows the bytes of; so text finds
//! it like any web font, by family, weight and `unicode-range`.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use lean_dom::Document;
use lean_js::{CanvasFont, FontText, FoundFont};
use lean_paint::{is_font, unpack_font, FontContext};
use lean_style::{FontFace, FontSource, FontStyle, SheetOptions, Stylesheet, Url};

use crate::canvas::DRAW_WAIT;
use crate::fonts;
use crate::images::{body_of, font_job, Asset};
use crate::options::LoadOptions;
use crate::pool::{fetch_one, Job};
use crate::script_host::Services;

const SCHEME: &str = "leanium-font:";
/// Most fonts of a document, and the most bytes of all of them, unpacked.
const MAX_FACES: usize = 512;
const MAX_BYTES: usize = 64 << 20;
const MAX_RULES: usize = 4096;

/// A font that is here.
#[derive(Clone)]
pub(crate) struct Own {
    pub face: FontFace,
    pub url: String,
    pub data: Arc<Vec<u8>>,
}

#[derive(Default)]
pub(crate) struct ScriptFonts {
    /// Rules sent for by the session, indexed by Asset::Font::rule.
    /// The flag stays set through source retries and until registration.
    requested: BTreeMap<usize, (FontFace, bool)>,
    next_rule: usize,
    /// Specific faces requested by FontFace.load().
    pub explicit: Vec<FontFace>,
    pub observed: bool,
    pub dirty: bool,
    /// By the number of the `FontFace`.
    here: HashMap<u32, Own>,
    /// Those that are fetched.
    flying: HashMap<u32, FontFace>,
    /// Those that are shown, in this order.
    shown: Vec<u32>,
    /// Their rules.
    pub sheet: String,
    /// To be sent for by the session.
    pub jobs: Vec<(Asset, Job)>,
    /// Who waits for the fonts of a text.
    pub waits: Vec<u32>,
    /// What script is to be told: the number, and whether its font is here.
    pub answers: Vec<(u32, bool)>,
    /// Others are shown now, so text has other sizes.
    pub changed: bool,
}

impl ScriptFonts {
    /// Record a direct request once, independently of text already in the layout.
    pub fn request(&mut self, face: &FontFace, rules: &[FontFace]) -> bool {
        if self.explicit.contains(face) || self.requested(face) {
            return false;
        }
        if self.explicit.len() + self.requested.len() >= MAX_RULES {
            self.prune(rules);
            if self.explicit.len() + self.requested.len() >= MAX_RULES {
                return false;
            }
        }
        self.explicit.push(face.clone());
        true
    }

    /// Jobs and fonts awaiting registration keep their numbers across sheet changes.
    pub fn prune(&mut self, rules: &[FontFace]) {
        self.requested
            .retain(|_, (face, pending)| *pending || rules.contains(face));
    }

    pub fn record(&mut self, face: &FontFace, pending: bool) -> Option<usize> {
        if self.requested.len() + self.explicit.len() >= MAX_RULES || self.requested(face) {
            return None;
        }
        let rule = self.next_rule;
        self.next_rule = rule.checked_add(1)?;
        self.requested.insert(rule, (face.clone(), pending));
        Some(rule)
    }

    pub fn face(&self, rule: usize) -> Option<&FontFace> {
        self.requested.get(&rule).map(|(face, _)| face)
    }

    pub fn requested(&self, face: &FontFace) -> bool {
        self.requested.values().any(|(f, _)| f == face)
    }

    pub fn finished(&mut self, rule: usize) {
        if let Some((_, pending)) = self.requested.get_mut(&rule) {
            *pending = false;
            self.dirty = true;
        }
    }

    /// Whether the session has something to do for them.
    pub fn is_due(&self) -> bool {
        (self.observed && self.dirty) || !(self.jobs.is_empty() && self.waits.is_empty() && self.answers.is_empty())
    }

    /// The font of a rule from [`sheet`](Self::sheet).
    pub fn of_rule(&self, rule: &FontFace) -> Option<&Own> {
        let Some(FontSource::Url { url, .. }) = rule.sources.first() else { return None };
        self.shown.iter().filter_map(|n| self.here.get(n)).find(|own| url.starts_with(SCHEME) && own.url == **url)
    }

    fn number(&self, rule: &FontFace) -> u32 {
        let Some(own) = self.of_rule(rule) else { return 0 };
        self.here.iter().find(|h| h.1.url == own.url).map_or(0, |h| *h.0)
    }

    fn keep(&mut self, number: u32, face: &FontFace, data: Vec<u8>) -> bool {
        let data = Arc::new(data);
        if !is_font(&data) || !self.make_room(data.len()) {
            return false;
        }
        // Another one for each font of the process: contexts outlive documents.
        static LAST: AtomicU64 = AtomicU64::new(0);
        let url = format!("{SCHEME}{}", LAST.fetch_add(1, Ordering::Relaxed));
        // As it will be found among the rules.
        let Some(face) = first_face(&rule(face, &url), None) else { return false };
        self.here.insert(number, Own { face, url, data });
        true
    }

    /// Whether there is room for a font of so many bytes. Those that are not shown go for it,
    /// the oldest first; script loads one again if it wants to show it after all.
    fn make_room(&mut self, size: usize) -> bool {
        let shown: usize = self.shown.iter().filter_map(|n| self.here.get(n)).map(|own| own.data.len()).sum();
        if self.shown.len() >= MAX_FACES || shown.saturating_add(size) > MAX_BYTES {
            return false;
        }
        let mut bytes: usize = self.here.values().map(|own| own.data.len()).sum();
        let mut hidden: Vec<u32> = self.here.keys().copied().filter(|n| !self.shown.contains(n)).collect();
        hidden.sort_unstable_by(|a, b| b.cmp(a));
        while self.here.len() >= MAX_FACES || bytes.saturating_add(size) > MAX_BYTES {
            let Some(old) = hidden.pop().and_then(|n| self.here.remove(&n)) else { return false };
            bytes -= old.data.len();
        }
        true
    }

    fn write(&mut self) {
        self.sheet = self.shown.iter().filter_map(|n| self.here.get(n)).map(|own| rule(&own.face, &own.url)).collect();
        self.changed = true;
    }
}

/// Only the first rule: a page can close it and begin another one.
fn first_face(css: &str, base_url: Option<Url>) -> Option<FontFace> {
    let sheet = Stylesheet::parse(css, &SheetOptions { base_url, quirks: false });
    // The iterator has to go before the sheet.
    let face = sheet.font_faces().next().cloned();
    face
}

/// What script has said, as a rule.
fn read(text: &FontText, base: &Url) -> Option<FontFace> {
    let css = format!(
        "@font-face{{font-family:x;src:{};font-style:{};font-weight:{};font-stretch:{};unicode-range:{};font-display:{}}}",
        text.source, text.style, text.weight, text.stretch, text.unicode_range, text.display
    );
    let mut face = first_face(&css, Some(base.clone()))?;
    let family = text.family.trim();
    let bare = ['"', '\''].iter().find_map(|q| family.strip_prefix(*q)?.strip_suffix(*q));
    face.family = bare.unwrap_or(family).trim().into();
    (!face.family.is_empty()).then_some(face)
}

fn rule(face: &FontFace, url: &str) -> String {
    let mut out = String::from("@font-face{font-family:\"");
    for c in face.family.chars() {
        match c {
            '"' | '\\' => out.extend(['\\', c]),
            c if c.is_control() => drop(write!(out, "\\{:x} ", u32::from(c))),
            c => out.push(c),
        }
    }
    let (low, high) = face.weight;
    let (narrow, wide) = face.stretch;
    let _ = write!(out, "\";src:url(\"{url}\");font-weight:{low} {high};font-stretch:{}% {}%", narrow * 100.0, wide * 100.0);
    if let Some(style) = &face.style {
        let _ = write!(out, ";font-style:{}", word(style));
    }
    for (i, (from, to)) in face.unicode_range.iter().enumerate() {
        let _ = write!(out, "{}U+{from:x}-{to:x}", if i == 0 { ";unicode-range:" } else { "," });
    }
    out.push('}');
    out
}

fn word(style: &FontStyle) -> &'static str {
    match style {
        FontStyle::Normal => "normal",
        FontStyle::Italic => "italic",
        FontStyle::Oblique => "oblique",
    }
}

/// The job for a font of script, from its first usable source from `from` on.
fn job_of(number: u32, face: &FontFace, from: usize, opts: &LoadOptions) -> Option<(Asset, Job)> {
    let (asset, job) = font_job(std::slice::from_ref(face), 0, from, opts)?;
    let Asset::Font { source, .. } = asset else { return None };
    Some((Asset::ScriptFont { number, source }, job))
}

impl Services {
    fn font_origin(&self) -> String {
        self.page.security.url().origin().ascii_serialization()
    }

    /// Whether web fonts are loaded at all.
    pub fn loads_fonts(&self) -> bool {
        self.pictures.loader.as_ref().is_some_and(|l| l.opts.load_fonts)
    }

    /// For [`FontOrder::Load`](lean_js::FontOrder::Load). With `waits`, the font is fetched at
    /// once; else it is `None`, and there is a job for the session.
    pub fn load_script_font(&mut self, doc: &Document, number: u32, text: &FontText, data: Option<Vec<u8>>, waits: bool) -> Option<bool> {
        let opts = self.pictures.loader.as_ref().map(|l| l.opts.clone()).unwrap_or_default();
        if number == 0 || self.script_fonts.here.contains_key(&number) || self.script_fonts.flying.len() >= MAX_FACES {
            return Some(false);
        }
        let Some(data) = data else {
            let base = self.page.security.base(doc);
            let Some(face) = read(text, &base).filter(|_| self.loads_fonts()) else { return Some(false) };
            if waits {
                return Some(self.fetch_script_font(number, &face, &opts));
            }
            let Some(job) = job_of(number, &face, 0, &opts) else { return Some(false) };
            self.script_fonts.jobs.push(job);
            self.script_fonts.flying.insert(number, face);
            return None;
        };
        let text = FontText { source: "local(x)".into(), ..text.clone() };
        let face = read(&text, self.page.security.url()).filter(|_| data.len() <= opts.max_font_bytes);
        let Some(face) = face else { return Some(false) };
        Some(unpack_font(data).is_ok_and(|data| self.script_fonts.keep(number, &face, data)))
    }

    fn fetch_script_font(&mut self, number: u32, face: &FontFace, opts: &LoadOptions) -> bool {
        let Some(loader) = &self.pictures.loader else { return false };
        let mut from = 0;
        while let Some((Asset::ScriptFont { source, .. }, mut job)) = job_of(number, face, from, opts) {
            job.timeout = job.timeout.min(DRAW_WAIT);
            let fetched = fetch_one(&loader.client, &self.page.security, &job, &loader.budget).and_then(body_of);
            if let Some(data) = fetched.ok().and_then(|b| unpack_font(b.bytes).ok()) {
                if self.script_fonts.keep(number, face, data) {
                    return true;
                }
            }
            from = source + 1;
        }
        false
    }

    /// What the session has fetched, unpacked. It has an answer for script or the job for the
    /// next source after that.
    pub fn script_font_arrived(&mut self, number: u32, source: usize, data: Option<Vec<u8>>, opts: &LoadOptions) {
        let own = &mut self.script_fonts;
        let Some(face) = own.flying.get(&number).cloned() else { return };
        let done = data.is_some_and(|data| own.keep(number, &face, data));
        if let Some(next) = job_of(number, &face, source + 1, opts).filter(|_| !done) {
            return own.jobs.push(next);
        }
        own.flying.remove(&number);
        own.answers.push((number, done));
    }

    /// Text may use the font from now on, in `fonts` at once. `false` if it is not here (any
    /// more), or cannot be used.
    pub fn show_script_font(&mut self, number: u32, fonts: &FontContext) -> bool {
        let origin = self.font_origin();
        let own = &mut self.script_fonts;
        let Some(font) = own.here.get(&number).filter(|_| !own.shown.contains(&number)) else { return false };
        // One that could not be taken away before is there already.
        if !fonts::register(fonts, &origin, &font.face, &font.url, font.data.to_vec()) && !fonts::is_here(fonts, &origin, &font.face) {
            return false;
        }
        own.shown.push(number);
        own.write();
        // The sheets are collected again, as if one had arrived.
        self.arrivals += 1;
        true
    }

    /// Not any more. It can be shown again.
    pub fn hide_script_font(&mut self, number: u32, fonts: &FontContext) -> bool {
        let own = &mut self.script_fonts;
        let Some(at) = own.shown.iter().position(|n| *n == number) else { return false };
        own.shown.remove(at);
        if let Some(font) = own.here.get(&number) {
            fonts::unregister(fonts, &font.face, &font.url);
        }
        own.write();
        self.arrivals += 1;
        true
    }

    /// Only consulted by the lazy CSS Font Loading bindings.
    pub fn sheet_list(&self, rules: &[FontFace], fonts: Option<&FontContext>) -> Vec<lean_js::SheetFont> {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let origin = self.font_origin();
        let own = &self.script_fonts;
        let mut out = Vec::new();
        let mut bytes = 0usize;
        for (rule, face) in rules.iter().enumerate().take(MAX_RULES) {
            if own.of_rule(face).is_some() {
                continue;
            }
            let mut range = String::new();
            for &(a, b) in &face.unicode_range {
                if range.len() > 4 << 20 {
                    return out;
                }
                if !range.is_empty() {
                    range.push_str(", ");
                }
                let _ = write!(range, "U+{a:X}");
                if a != b {
                    let _ = write!(range, "-{b:X}");
                }
            }
            if range.is_empty() {
                range.push_str("U+0-10FFFF");
            }
            bytes = bytes.saturating_add(range.len()).saturating_add(face.family.len());
            if bytes > 4 << 20 {
                break;
            }
            let mut key = DefaultHasher::new();
            for source in &face.sources {
                match source {
                    FontSource::Url { url, format } => (url, format).hash(&mut key),
                    FontSource::Local(name) => name.hash(&mut key),
                }
            }
            let (low, high) = face.weight;
            let status = if fonts.is_some_and(|f| fonts::is_here(f, &origin, face)) {
                "loaded"
            } else if let Some((_, pending)) = own.requested.values().find(|(f, _)| f == face) {
                if *pending { "loading" } else { "error" }
            } else if self.canvas_fonts.done.contains(face) {
                "error"
            } else if own.explicit.contains(face) {
                "loading"
            } else {
                "unloaded"
            };
            out.push(lean_js::SheetFont {
                rule,
                key: key.finish().to_string(),
                family: face.family.to_string(),
                style: face.style.as_ref().map_or("normal", word),
                weight: if low == high { low.to_string() } else { format!("{low} {high}") },
                range,
                status,
            });
        }
        out
    }

    /// The faces of `rules` that a text needs, and whether they are in `fonts`.
    pub fn found_fonts(&self, rules: &[FontFace], fonts: Option<&FontContext>, font: &CanvasFont, text: &str) -> Vec<FoundFont> {
        let origin = self.font_origin();
        let found = fonts::needed_by(rules, font, text).into_iter().filter_map(|i| rules.get(i).map(|face| (i, face)));
        found
            .map(|(rule, face)| FoundFont {
                rule,
                number: self.script_fonts.number(face),
                here: fonts.is_some_and(|f| fonts::is_here(f, &origin, face)),
                family: face.family.to_string(),
                style: face.style.as_ref().map_or("normal", word),
                weight: face.weight,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(family: &str, source: &str, range: &str) -> FontText {
        let word = |s: &str| s.to_owned();
        FontText {
            family: word(family),
            source: word(source),
            style: word("italic"),
            weight: word("300 700"),
            stretch: word("normal"),
            unicode_range: word(range),
            display: word("auto"),
        }
    }

    #[test]
    fn font_requests_keep_pending_numbers_when_rules_disappear() {
        let mut all = ScriptFonts::default();
        let old = first_face("@font-face{font-family:a;src:local(a)}", None).unwrap();
        let pending = first_face("@font-face{font-family:b;src:url(https://a.test/b)}", None).unwrap();
        let current = first_face("@font-face{font-family:c;src:local(c)}", None).unwrap();
        assert!(fonts::source(&old, 0).is_none());
        assert!(all.request(&old, std::slice::from_ref(&old)));
        let face = all.explicit.pop().unwrap();
        let gone = all.record(&face, true).unwrap();
        all.finished(gone);
        let active = all.record(&pending, true).unwrap();
        let kept = all.record(&current, false).unwrap();
        all.prune(std::slice::from_ref(&current));
        assert!(all.face(gone).is_none());
        assert_eq!(all.face(active), Some(&pending));
        assert_eq!(all.face(kept), Some(&current));
        assert!(all.record(&current, true).is_none());
        assert_ne!(all.record(&old, true).unwrap(), active);
        all.finished(active);
        all.prune(&[]);
        assert!(all.face(active).is_none());
        assert!(all.requested(&old));
    }

    #[test]
    fn font_requests_share_a_limit_across_batches() {
        let mut all = ScriptFonts::default();
        let mut face = first_face("@font-face{font-family:x;src:local(x)}", None).unwrap();
        for i in 0..MAX_RULES {
            face.family = i.to_string().into();
            all.record(&face, true).unwrap();
        }
        face.family = "next".into();
        let rules = std::slice::from_ref(&face);
        assert!(!all.request(&face, rules));
        assert!(all.record(&face, false).is_none());
        all.finished(0);
        assert!(all.request(&face, rules));
        assert!(!all.request(&face, rules));
        assert!(all.record(&FontFace::default(), false).is_none());
        let next = all.explicit.pop().unwrap();
        all.record(&next, false).unwrap();
        assert_eq!(all.requested.len(), MAX_RULES);
    }

    #[test]
    fn fonts_that_are_not_shown_make_room() {
        let base = Url::parse("https://a.test/").unwrap();
        let face = read(&text("x", "url(a)", "U+41"), &base).unwrap();
        let mut all = ScriptFonts::default();
        let own = |bytes: usize| Own { face: face.clone(), url: String::new(), data: Arc::new(vec![0; bytes]) };
        for n in 1..=MAX_FACES as u32 {
            assert!(all.make_room(1));
            all.here.insert(n, own(1));
        }
        all.shown = vec![1, 3];
        // The oldest that is not shown goes.
        assert!(all.make_room(1));
        assert!(all.here.contains_key(&1) && !all.here.contains_key(&2) && all.here.contains_key(&3));
        assert_eq!(all.here.len(), MAX_FACES - 1);
        // All the others go for one that is large, and nothing goes for one that is too large.
        assert!(!all.make_room(MAX_BYTES));
        assert_eq!(all.here.len(), MAX_FACES - 1);
        assert!(all.make_room(MAX_BYTES - 2));
        assert_eq!(all.here.len(), 2);
        all.shown = (1..=MAX_FACES as u32).collect();
        assert!(!all.make_room(1));
    }

    #[test]
    fn only_a_font_is_kept() {
        let base = Url::parse("https://a.test/").unwrap();
        let face = read(&text("x", "url(a)", "U+41"), &base).unwrap();
        let mut all = ScriptFonts::default();
        for damaged in [&b"OTTO"[..], b"OTTO and rubbish after it, more than a header has", b"\0\x01\0\0\0\x01\0\0\0\0\0\0", b""] {
            assert!(!all.keep(1, &face, damaged.to_vec()));
        }
        assert!(all.here.is_empty());
    }

    #[test]
    fn what_script_says_is_one_rule() {
        let base = Url::parse("https://a.test/b/").unwrap();
        let face = read(&text("'A \"b\\'", "url(c.woff2) format('woff2')", "U+41-5a, U+61"), &base).unwrap();
        assert_eq!(&*face.family, "A \"b\\");
        assert_eq!((face.weight, face.unicode_range.len()), ((300, 700), 2));
        assert!(matches!(&face.sources[..], [FontSource::Url { url, .. }] if &**url == "https://a.test/b/c.woff2"));
        // It is the same after the way through the sheet.
        let again = first_face(&rule(&face, "leanium-font:1"), None).unwrap();
        assert_eq!((&again.family, again.weight, &again.unicode_range, again.stretch), (&face.family, face.weight, &face.unicode_range, face.stretch));
        assert_eq!(again.style, face.style);
        // Nothing else gets into it.
        let evil = "url(a)} * { color: red } @font-face { font-family: z; src: url(b)";
        let face = read(&text("x", evil, "U+41"), &base).unwrap();
        assert_eq!((&*face.family, face.sources.len()), ("x", 1));
    }
}
