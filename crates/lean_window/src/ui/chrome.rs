//! Geometry and content shared by the isolated Rune view and window tests.
//! All positions are in the window's logical coordinates, including scroll.
use super::*;
use rune_core::color::Color as Ink;
use std::ops::Range;

pub(super) fn ink(c: Color) -> Ink {
    Ink::srgba_u8(c.r, c.g, c.b, c.a)
}

pub(super) struct Theme {
    pub strip: Ink,
    pub surface: Ink,
    pub field: Ink,
    pub text: Ink,
    pub secondary: Ink,
    pub accent: Ink,
    pub line: Ink,
    pub on_accent: Ink,
}

impl Theme {
    pub fn new(c: &Colors, private: bool) -> Self {
        let dark = colors::is_dark(colors::pixel(c.surface));
        let pair = |day, night| Ink::srgb(if dark { night } else { day });
        Self {
            strip: if private {
                ink(c.private)
            } else {
                pair(0xececec, 0x1b1b1d)
            },
            surface: pair(0xffffff, 0x1e1e20),
            field: pair(0xf1f2f4, 0x303034),
            text: pair(0x1d1d1f, 0xededed),
            // Darken the light hint colour on the grey field.
            secondary: pair(0x606065, 0xababaf),
            accent: pair(0x0a5fd6, 0x6ca8ff),
            line: pair(0xd8d8da, 0x3c3c40),
            on_accent: pair(0xffffff, 0x1b1b1d),
        }
    }
}

#[derive(PartialEq)]
pub(super) struct Tab {
    pub index: usize,
    pub bounds: Rect,
    pub title: String,
    pub full_title: Option<String>,
    pub active: bool,
    pub over: bool,
    pub close: bool,
    pub signed: bool,
    pub inset: f32,
    pub room: f32,
}

pub(super) fn tabs(s: &State, w: f32) -> Vec<Tab> {
    let row = TabRow {
        tabs: s.tabs.len(),
        pinned: s.pinned,
    };
    let mut visible = Vec::new();
    for (i, title) in s.tabs.iter().enumerate() {
        let (x, width) = s.ends.tab(w, row, i);
        if x >= s.ends.limit(w) {
            break;
        }
        if x + width <= s.ends.left || s.decorations.get(i).is_some_and(|d| d.header) {
            continue;
        }
        let active = i == s.active;
        let over = matches!(s.hover, Some(Zone::Tab(j) | Zone::CloseTab(j) | Zone::Sound(j)) if j == i);
        let selected = s.decorations.get(i).is_some_and(|d| d.selected);
        let picture = s.icons.get(i).is_some_and(Option::is_some);
        let signed = width >= SIGNED && s.sounds.get(i).copied().unwrap_or_default() != Sound::None;
        let inset = if picture { 32.0 } else { 10.0 };
        let reserve = if signed {
            44.0
        } else if width >= 60.0 {
            26.0
        } else {
            4.0
        };
        visible.push(Tab {
            index: i,
            bounds: Rect::new(x, TABS - 28.0, width, 28.0),
            full_title: None,
            title: if i < s.pinned {
                if picture {
                    String::new()
                } else {
                    lean_paint::graphemes(title.trim_start())
                        .next()
                        .map_or("•", |(_, g)| g)
                        .to_owned()
                }
            } else {
                title.clone()
            },
            signed,
            active,
            over: over || selected,
            close: width >= 60.0 && (active || over || selected),
            inset,
            room: (width - inset - reserve).max(0.0),
        });
    }
    visible
}

/// Locate only the displayed authority. Confirm it against the URL parser,
/// including international labels already chosen by the window's host policy.
pub(super) fn host(text: &str) -> Option<Range<usize>> {
    let url = lean_style::Url::parse(text).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let from = text.find("://")? + 3;
    let authority = text[from..].split(['/', '?', '#']).next()?;
    let server = authority.rsplit('@').next()?;
    let name = if server.starts_with('[') {
        &server[..=server.find(']')?]
    } else {
        server.split(':').next()?
    };
    let start = from + authority.len() - server.len();
    let check = lean_style::Url::parse(&format!("https://{name}/")).ok()?;
    (check.host_str()? == url.host_str()?).then_some(start..start + name.len())
}

/// A narrow field keeps the end of the host in sight. The editor always
/// retains the complete address, including credentials, port and path.
#[cfg(test)]
pub(super) fn address(bar: &Toolbar, text: &str, room: f32) -> (String, Option<Range<usize>>) {
    let Some(range) = host(text) else {
        return (text.to_owned(), None);
    };
    if bar.width_of(&text[..range.end]) <= room {
        return (text.to_owned(), Some(range));
    }
    let name = &text[range];
    let shown = bar.end_of(name, room - bar.width_of("…"));
    let shown = if shown == name { format!("…{name}") } else { shown };
    let len = shown.len();
    (shown, Some(0..len))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_server_is_emphasised() {
        let bar = Toolbar::new();
        for (url, name) in [
            ("https://example.net@real.test:8443/example.net", "real.test"),
            ("http://[::1]:8000/?host=wrong", "[::1]"),
            ("https://bücher.de/#bücher.de", "bücher.de"),
        ] {
            let (shown, range) = address(&bar, url, 900.0);
            assert_eq!(shown, url);
            assert_eq!(&shown[range.unwrap()], name);
        }
        assert!(host("about:settings").is_none());
        let long = format!("https://{}example.org/path", "lange-subdomain.".repeat(7));
        let (short, _) = address(&bar, &long, 130.0);
        assert!(short.starts_with('…') && short.ends_with("example.org"), "{short}");
        assert!(bar.width_of(&short) <= 130.0);
    }

    #[test]
    fn rune_text_contrast_in_linear_srgb() {
        let y = |c: Ink| 0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b;
        for dark in [false, true] {
            for private in [false, true] {
                let c = colors::of(dark);
                let t = Theme::new(c, private);
                for (fg, bg) in [
                    (t.text, t.surface),
                    (t.text, t.field),
                    (t.secondary, t.field),
                    (t.secondary, t.surface),
                    (t.on_accent, t.accent),
                    (if private { ink(c.on_private) } else { t.text }, t.strip),
                    (t.accent, t.surface),
                ] {
                    let (a, b) = (y(fg), y(bg));
                    assert!((a.max(b) + 0.05) / (a.min(b) + 0.05) >= 4.5);
                }
                assert_ne!(t.line, t.surface);
            }
        }
    }
}

#[cfg(test)]
pub(super) fn sample<'a>(titles: &'a [String], edit: &'a LineEdit) -> State<'a> {
    State {
        ends: Ends::default(),
        tabs: titles,
        decorations: &[],
        icons: &[],
        active: 0,
        back: true,
        forward: true,
        loading: false,
        edit,
        focused: false,
        hover: None,
        downloads: false,
        media: false,
        find: None,
        full: None,
        translation: None,
        zoom: None,
        refused: None,
        asks: None,
        private: false,
        star: Some(false),
        marks: None,
        pinned: 0,
        sounds: &[],
        extensions: &[],
    }
}

#[test]
fn visible_slots_and_browser_hits_agree_without_title_reflow() {
    let labels: Vec<_> = (0..60)
        .map(|i| format!("Überprüfung der Geräteeinstellungen {i}"))
        .collect();
    let mut bar = Toolbar::new();
    let mut edit = LineEdit::default();
    edit.set("https://example.org/a");
    let mut s = sample(&labels, &edit);
    for w in [360.0, 480.0, 940.0, 1280.0] {
        s.ends = Ends::default();
        for active in [0, 59] {
            s.active = active;
            s.ends.shift(w, labels.len().into(), 0.0, Some(active));
            s.hover = None;
            let visible = tabs(&s, w);
            assert!(visible.len() < labels.len());
            let tab = visible.iter().find(|t| t.active).unwrap();
            assert!(tab.close && tab.room > 0.0 && tab.inset == 10.0);
            assert_eq!(tab.title, labels[active]);
            let hit = |x| zone_at(w, s.ends, labels.len(), x, 18.0);
            assert_eq!(hit(tab.bounds.x + 14.0), Some(Zone::Tab(active)));
            assert_eq!(hit(tab.bounds.right() - 10.0), Some(Zone::CloseTab(active)));
            let quiet = visible.iter().find(|t| !t.active).unwrap();
            assert!(!quiet.close && !quiet.over);
            s.hover = Some(Zone::Tab(quiet.index));
            let over = tabs(&s, w).into_iter().find(|t| t.index == quiet.index).unwrap();
            assert!(over.close && over.over);
            assert_eq!((over.bounds, over.room), (quiet.bounds, quiet.room));
        }
        for dark in [false, true] {
            bar.colors = colors::of(dark);
            for private in [false, true] {
                s.private = private;
                bar.draw(&s, w as u32, 1.0);
                assert_eq!(bar.size(), (w as u32, HEIGHT as u32));
                assert!(bar.pixels().pixels.contains(&colors::pixel(bar.colors.ink)));
            }
        }
    }
}
