//! What few pages set about the look of text, in terms of `lean_paint`.

use std::rc::Rc;

use lean_paint::{Color, FontFeature, FontRequest, FontVariation};
use lean_style::{
    BackgroundBox, ComputedStyle, Contain, FineStyle, FontKerning, FontSynthesis,
    FontVariantAlternates, FontVariantCaps, FontVariantPosition, OpticalSizing, Overflow,
    TextStyle,
};

use crate::boxes::{BoxRec, Tree, NONE};
use crate::engine::finite;
use crate::paint_box::color;

/// More features than fonts have. Longer lists are cut off, as each piece of
/// text costs time for all of them.
const FEATURES: usize = 512;
/// The same for axes; fonts seldom have ten.
const AXES: usize = 64;

/// Keywords of `font-variant-*` and the features they stand for.
const LIGATURES: &[(&str, &[u8])] = &[
    ("common-ligatures", b"liga+clig+"),
    ("no-common-ligatures", b"liga-clig-"),
    ("discretionary-ligatures", b"dlig+"),
    ("no-discretionary-ligatures", b"dlig-"),
    ("historical-ligatures", b"hlig+"),
    ("no-historical-ligatures", b"hlig-"),
];
const CONTEXTS: &[(&str, &[u8])] = &[
    ("none", b"liga-clig-dlig-hlig-calt-"),
    ("contextual", b"calt+"),
    ("no-contextual", b"calt-"),
];
const NUMBERS: &[(&str, &[u8])] = &[
    ("lining-nums", b"lnum+"),
    ("oldstyle-nums", b"onum+"),
    ("proportional-nums", b"pnum+"),
    ("tabular-nums", b"tnum+"),
    ("diagonal-fractions", b"frac+"),
    ("stacked-fractions", b"afrc+"),
    ("ordinal", b"ordn+"),
    ("slashed-zero", b"zero+"),
];
const EAST_ASIAN: &[(&str, &[u8])] = &[
    ("jis78", b"jp78+"),
    ("jis83", b"jp83+"),
    ("jis90", b"jp90+"),
    ("jis04", b"jp04+"),
    ("simplified", b"smpl+"),
    ("traditional", b"trad+"),
    ("full-width", b"fwid+"),
    ("proportional-width", b"pwid+"),
    ("ruby", b"ruby+"),
];

/// The features of a text, one of each tag and sorted by them; mostly none.
pub fn features(t: &TextStyle) -> Box<[FontFeature]> {
    let caps = caps(t);
    match t.fine.as_deref() {
        Some(fine) => all_features(fine, caps, t.letter_spacing != 0.0),
        None if caps.is_empty() => Box::default(),
        None => all_features(&FineStyle::default(), caps, false),
    }
}

/// The features for `font-variant-caps`. Small capitals are made from the large
/// ones, as few fonts have them; those of the font itself are only used if the
/// page does not want that.
fn caps(t: &TextStyle) -> &'static [u8] {
    let made = t.font_synthesis_small_caps == FontSynthesis::Auto;
    match t.font_variant_caps {
        FontVariantCaps::Normal => b"",
        FontVariantCaps::TitlingCaps => b"titl+",
        _ if made => b"",
        FontVariantCaps::SmallCaps => b"smcp+",
        FontVariantCaps::AllSmallCaps => b"c2sc+smcp+",
        FontVariantCaps::PetiteCaps => b"pcap+",
        FontVariantCaps::AllPetiteCaps => b"c2pc+pcap+",
        FontVariantCaps::Unicase => b"unic+",
    }
}

/// What comes later wins (CSS Fonts 4 section 7.2).
fn all_features(fine: &FineStyle, caps: &[u8], spaced: bool) -> Box<[FontFeature]> {
    let mut out: Vec<FontFeature> = Vec::new();
    let mut set = |tag: [u8; 4], value: u32| {
        out.retain(|f| f.tag != tag);
        out.push(FontFeature { tag, value });
    };
    let mut add = |table: &[(&str, &[u8])], has: &dyn Fn(&str) -> bool| {
        for (_, features) in table.iter().filter(|(word, _)| has(word)) {
            for f in features.as_chunks::<5>().0 {
                let [a, b, c, d, on] = *f;
                set([a, b, c, d], u32::from(on == b'+'));
            }
        }
    };
    // Rendering hints only supply defaults. Explicit feature settings still win.
    let fast = fine.text_rendering == lean_style::TextRendering::OptimizeSpeed;
    if fast {
        add(&[("", b"liga-clig-")], &|_| true);
    }
    if fine.font_kerning == FontKerning::None || fast && fine.font_kerning == FontKerning::Auto {
        add(&[("", b"kern-vkrn-")], &|_| true);
    }
    let ligatures = fine.font_variant_ligatures;
    if !ligatures.is_initial() {
        add(CONTEXTS, &|w| ligatures.has(w));
        // Letters that stand apart are never joined.
        if !spaced {
            add(LIGATURES, &|w| ligatures.has(w));
        }
    }
    add(&[("", caps)], &|_| true);
    if fine.font_variant_alternates == FontVariantAlternates::HistoricalForms {
        add(&[("", b"hist+")], &|_| true);
    }
    let numbers = fine.font_variant_numeric;
    if !numbers.is_initial() {
        add(NUMBERS, &|w| numbers.has(w));
    }
    let east_asian = fine.font_variant_east_asian;
    if !east_asian.is_initial() {
        add(EAST_ASIAN, &|w| east_asian.has(w));
    }
    match fine.font_variant_position {
        FontVariantPosition::Normal => {}
        FontVariantPosition::Sub => add(&[("", b"subs+")], &|_| true),
        FontVariantPosition::Super => add(&[("", b"sups+")], &|_| true),
    }
    let own = &fine.font_feature_settings;
    if !own.is_empty() {
        out.retain(|f| own.binary_search_by_key(&f.tag, |s| s.tag).is_err());
        out.extend(own.iter().take(FEATURES).map(|s| FontFeature {
            tag: s.tag,
            value: s.value as u32,
        }));
    }
    out.sort_unstable_by_key(|f| f.tag);
    out.into()
}

/// Adds the axes of variable fonts.
pub fn vary(t: &TextStyle, request: &mut FontRequest) {
    let Some(fine) = t.fine.as_deref() else {
        return;
    };
    let own = fine.font_variation_settings.iter().take(AXES);
    request.variations = own.map(|s| FontVariation::new(s.tag, s.value)).collect();
    request.optical_sizing = fine.font_optical_sizing == OpticalSizing::Auto;
}

/// The colour of the letters, which may be another one than that of the lines.
pub fn ink(st: &ComputedStyle) -> Color {
    let fill = st.text.fine.as_deref().map(|f| f.text_fill_color);
    color(fill.unwrap_or(lean_style::Color::Current), st)
}

/// Width and colour of the outline of the letters, if it can be seen.
pub fn stroke(st: &ComputedStyle) -> Option<(f32, Color)> {
    let fine = st.text.fine.as_deref()?;
    let c = color(fine.text_stroke_color, st);
    (fine.text_stroke_width > 0.0 && c.a > 0).then_some((fine.text_stroke_width, c))
}

/// How far the underline is moved from its usual place.
pub fn underline_offset(st: &ComputedStyle) -> Option<f32> {
    let offset = st.text.fine.as_deref()?.text_underline_offset.as_ref()?;
    Some(finite(offset.resolve(st.text.font_size)).clamp(-FAR, FAR))
}

/// What a clipping box shows if it is not simply its padding box.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shown {
    /// The box it counts from.
    pub from: BackgroundBox,
    /// How much more there is to the left and right, above and below.
    pub more: [f32; 2],
}

impl Shown {
    /// Whether nothing is cut off in one of the directions.
    pub fn is_open(&self) -> bool {
        self.more.contains(&OPEN)
    }
}

/// Further than anything goes, in px.
const OPEN: f32 = 1e7;

/// How the area that a clipping box shows is not its padding box: because of
/// `overflow-clip-margin`, which only counts where nothing can be scrolled, or
/// if only one direction has `overflow: clip`.
#[inline]
pub fn shown(st: &ComputedStyle) -> Option<Shown> {
    let l = &st.layout;
    let one = (l.overflow_x == Overflow::Visible) != (l.overflow_y == Overflow::Visible);
    match one || st.rare.extra.is_some() {
        true => shown_more(st),
        false => None,
    }
}

#[inline(never)]
fn shown_more(st: &ComputedStyle) -> Option<Shown> {
    let m = st.extra().overflow_clip_margin;
    let both = [st.layout.overflow_x, st.layout.overflow_y];
    let scrolls = |o: &Overflow| !matches!(o, Overflow::Visible | Overflow::Clip);
    if both.iter().any(scrolls) || !crate::build::clips(st) {
        return None;
    }
    let all = st.contains().has(Contain::PAINT);
    let margin = finite(m.margin).clamp(0.0, FAR);
    let more = both.map(|o| match o == Overflow::Visible && !all {
        true => OPEN,
        false => margin,
    });
    let from = m.from;
    (from != BackgroundBox::PaddingBox || more != [0.0; 2]).then_some(Shown { from, more })
}

/// Lines and outlines do not get further from their text, in px.
const FAR: f32 = 10_000.0;

/// How far lines and outlines may be from the text of a style, beyond what is
/// usual; mostly nothing.
pub fn spread(st: &ComputedStyle) -> f32 {
    let Some(fine) = st.text.fine.as_deref() else {
        return 0.0;
    };
    let line = underline_offset(st).unwrap_or(0.0).abs();
    // Corners reach out by the miter limit of 4 at most.
    line.max(finite(fine.text_stroke_width) * 2.0).min(FAR)
}

/// The same for the text of a box, whose lines may be those of boxes around.
#[inline]
pub fn reach(t: &Tree, styles: &[Rc<ComputedStyle>], text: &BoxRec) -> f32 {
    match text.deco() == NONE && styles[text.style as usize].text.fine.is_none() {
        true => 0.0,
        false => far_reach(t, styles, text),
    }
}

fn far_reach(t: &Tree, styles: &[Rc<ComputedStyle>], text: &BoxRec) -> f32 {
    let mut far = spread(&styles[text.style as usize]);
    let mut next = text.deco();
    if next == crate::boxes::NONE {
        return far;
    }
    // As many as are painted.
    for _ in 0..17 {
        let Some(d) = t.decos.get(next as usize) else {
            break;
        };
        far = far.max(spread(&styles[d.style as usize]));
        next = d.parent;
    }
    far
}
