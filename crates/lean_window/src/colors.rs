//! The colours of what the browser draws itself, for a light system and for a dark one: here and
//! nowhere else. Its own pages have theirs in `pages.rs`.
//!
//! Text has a contrast of 4.5 to 1 at least to all that it is written on, see the test.

use lean_paint::Color;

/// Those of one look.
pub(crate) struct Colors {
    /// Behind the tabs.
    pub strip: Color,
    /// The tab in front, the bar, and what lies over a page.
    pub surface: Color,
    /// Fields and plain buttons on that.
    pub field: Color,
    pub ink: Color,
    /// Text that matters less, or cannot be chosen.
    pub faint: Color,
    /// The outline of lists, fields and boxes. Not for text.
    pub edge: Color,
    /// The fine line around what lies over a page, which its shadow sets off too. Not for text.
    pub line: Color,
    pub shade: Color,
    /// What is marked or has the keyboard, and what is written on it.
    pub accent: Color,
    pub on_accent: Color,
    /// Text that stands out.
    pub link: Color,
    pub warns: Color,
    /// Over what the pointer is on.
    pub hover: Color,
    /// Behind selected text.
    pub selected: Color,
    /// Behind the tabs of a private window, what is written there, and where the pointer is.
    pub private: Color,
    pub on_private: Color,
    pub private_hover: Color,
    /// The word for it in the address field.
    pub private_word: Color,
    /// Over a page while a card is asked about.
    pub veil: Color,
    /// Where there is no page yet, and where nobody knows what a page has looked like.
    pub blank: Color,
    pub unknown: Color,
    /// How bright scrollbars are over such a page.
    pub bar: u8,
}

/// Who fills the screen, and notes over a page. They are dark in both looks.
pub(crate) const NOTICE: Color = Color::rgb(32, 33, 36);
pub(crate) const PANEL: Color = Color::rgba(20, 22, 26, 215);
pub(crate) const ON_NOTICE: Color = Color::WHITE;

static LIGHT: Colors = Colors {
    strip: Color::rgb(222, 225, 230),
    surface: Color::WHITE,
    field: Color::rgb(241, 243, 244),
    ink: Color::rgb(32, 33, 36),
    faint: Color::rgb(95, 99, 104),
    edge: Color::rgb(128, 134, 139),
    line: Color::rgb(203, 207, 212),
    shade: Color::rgba(0, 0, 0, 64),
    accent: Color::rgb(26, 115, 232),
    on_accent: Color::WHITE,
    link: Color::rgb(11, 87, 208),
    warns: Color::rgb(179, 38, 30),
    hover: Color::rgba(0, 0, 0, 20),
    selected: Color::rgb(180, 213, 254),
    private: Color::rgb(62, 43, 92),
    on_private: Color::WHITE,
    private_hover: Color::rgba(255, 255, 255, 40),
    private_word: Color::rgb(62, 43, 92),
    veil: Color::rgba(0, 0, 0, 60),
    blank: Color::WHITE,
    unknown: Color::rgb(232, 232, 232),
    bar: 0x30,
};

static DARK: Colors = Colors {
    strip: Color::rgb(32, 33, 36),
    surface: Color::rgb(53, 54, 58),
    field: Color::rgb(71, 72, 77),
    ink: Color::rgb(232, 234, 237),
    faint: Color::rgb(189, 193, 198),
    edge: Color::rgb(142, 146, 151),
    line: Color::rgb(95, 99, 104),
    shade: Color::rgba(0, 0, 0, 130),
    accent: Color::rgb(138, 180, 248),
    on_accent: Color::rgb(32, 33, 36),
    link: Color::rgb(168, 199, 250),
    warns: Color::rgb(242, 184, 181),
    hover: Color::rgba(255, 255, 255, 28),
    selected: Color::rgb(63, 95, 143),
    private: Color::rgb(74, 52, 112),
    on_private: Color::WHITE,
    private_hover: Color::rgba(255, 255, 255, 40),
    private_word: Color::rgb(208, 188, 255),
    veil: Color::rgba(0, 0, 0, 120),
    blank: Color::rgb(32, 33, 36),
    unknown: Color::rgb(48, 49, 52),
    bar: 0xd0,
};

/// Those for a system, or a page, that is dark or not.
pub(crate) fn of(dark: bool) -> &'static Colors {
    if dark { &DARK } else { &LIGHT }
}

/// An opaque colour as a pixel.
pub(crate) fn pixel(c: Color) -> u32 {
    u32::from_be_bytes([255, c.r, c.g, c.b])
}

/// Whether a page with this background, a pixel, is dark.
pub(crate) fn is_dark(background: u32) -> bool {
    let [_, r, g, b] = background.to_be_bytes().map(u32::from);
    r * 3 + g * 6 + b < 1000
}

/// The contrast of two opaque colours as WCAG has it, from 1 to 21.
#[cfg(test)]
pub(crate) fn contrast(a: Color, b: Color) -> f64 {
    let part = |v: u8| {
        let v = f64::from(v) / 255.0;
        if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    let light = |c: Color| 0.2126 * part(c.r) + 0.7152 * part(c.g) + 0.0722 * part(c.b);
    let (a, b) = (light(a), light(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What is seen of `top` over something opaque.
    fn over(top: Color, below: Color) -> Color {
        let a = u32::from(top.a);
        let mix = |t: u8, b: u8| ((u32::from(t) * a + u32::from(b) * (255 - a) + 127) / 255) as u8;
        Color::rgb(mix(top.r, below.r), mix(top.g, below.g), mix(top.b, below.b))
    }

    #[test]
    fn the_scale_of_contrast() {
        assert!((contrast(Color::BLACK, Color::WHITE) - 21.0).abs() < 0.01);
        assert_eq!(contrast(Color::WHITE, Color::WHITE), 1.0);
        assert!((contrast(Color::rgb(118, 118, 118), Color::WHITE) - 4.54).abs() < 0.01);
    }

    #[test]
    fn text_can_be_read_in_both_looks() {
        for dark in [false, true] {
            let c = of(dark);
            let all = [
                ("tab", c.ink, c.strip),
                ("tab under the pointer", c.ink, over(c.hover, c.strip)),
                ("bar", c.ink, c.surface),
                ("button of the bar under the pointer", c.ink, over(c.hover, c.surface)),
                ("button that does nothing", c.faint, c.surface),
                ("address", c.ink, c.field),
                ("selected", c.ink, c.selected),
                ("count of the blocker", c.faint, c.field),
                ("size of the page", c.link, c.field),
                ("link", c.link, c.surface),
                ("button under the pointer", c.ink, over(c.hover, c.field)),
                ("marked entry", c.on_accent, c.accent),
                ("the same under the pointer", c.on_accent, over(c.hover, c.accent)),
                ("warning", c.warns, c.surface),
                ("private tab", c.on_private, c.private),
                ("private tab under the pointer", c.on_private, over(c.private_hover, c.private)),
                ("private", c.private_word, c.field),
                ("notice", ON_NOTICE, NOTICE),
                ("note over a white page", ON_NOTICE, over(PANEL, Color::WHITE)),
                ("note over a black page", ON_NOTICE, over(PANEL, Color::BLACK)),
            ];
            for (what, ink, ground) in all {
                let is = contrast(ink, ground);
                assert!(is >= 4.5, "{what}, dark {dark}: {is:.2}");
            }
            // What is no text needs 3 to 1.
            for (what, line, ground) in [
                ("outline", c.edge, c.surface),
                ("focus", c.accent, c.surface),
                ("focus in a page", c.accent, c.blank),
            ] {
                let is = contrast(line, ground);
                assert!(is >= 3.0, "{what}, dark {dark}: {is:.2}");
            }
        }
    }

    #[test]
    fn pages_are_dark_or_not() {
        assert!(is_dark(pixel(DARK.blank)) && is_dark(0xff00_0000));
        assert!(!is_dark(pixel(LIGHT.blank)) && !is_dark(0xff80_8080));
    }
}
