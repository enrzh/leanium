//! What few pages set about the look of text, in terms of `lean_paint`.

use lean_paint::{FontFeature, FontRequest, FontVariation};
use lean_style::{FineStyle, FontKerning, FontVariantPosition, OpticalSizing, TextStyle};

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
    match t.fine.as_deref() {
        Some(fine) => all_features(fine, t.letter_spacing != 0.0),
        None => Box::default(),
    }
}

/// What comes later wins (CSS Fonts 4 section 7.2).
fn all_features(fine: &FineStyle, spaced: bool) -> Box<[FontFeature]> {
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
    if fine.font_kerning == FontKerning::None {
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
