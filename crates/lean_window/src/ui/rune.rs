//! CPU presentation for the isolated window. A Runtime lives with its toolbar.
//! Browser remains the input owner, including IME, clipboard and accessibility.
use super::chrome::{self, ink, Theme};
use super::*;
use ::rune::{el, icon, row, text, Cx, El, Env, Family, Runtime, Span, TextStyle};
use rune_kit::glyphs;
use std::cell::RefCell;

#[derive(PartialEq)]
struct Bar {
    tabs: Vec<chrome::Tab>,
    viewport: Rect,
    controls: Vec<(Zone, Rect, bool)>,
    field: Rect,
    address: Option<(String, Option<std::ops::Range<usize>>, f32)>,
    focused: bool,
    hover: Option<Zone>,
    loading: bool,
    private: bool,
}

#[derive(PartialEq)]
enum Content {
    Bar(Bar),
    List(Vec<(String, bool, bool, Option<String>)>),
    Downloads(Vec<Row>, bool, f32),
    Notice(Vec<String>),
}

struct Scene {
    colors: &'static Colors,
    content: Content,
    pressed: Option<Zone>,
}

fn font(weight: f32) -> TextStyle {
    let name = if cfg!(target_os = "macos") {
        ".AppleSystemUIFont"
    } else if cfg!(windows) {
        "Segoe UI"
    } else {
        "system-ui"
    };
    TextStyle::new(TEXT, weight).family(Family::Named(name))
}

// Position a marker after unconstrained single-line text. Rune lays out the
// same font, bold span and device scale here as in the actual field.
fn advance(value: &str, host: std::ops::Range<usize>, scale: f32) -> f32 {
    text_advance(value, host, scale, 400.0)
}

fn text_advance(value: &str, host: std::ops::Range<usize>, scale: f32, weight: f32) -> f32 {
    type Sample = (String, std::ops::Range<usize>, f32);
    fn measure(s: &Sample, _: &mut Cx<Sample>) -> El {
        row()
            .w_full()
            .h_full()
            .child(
                text(s.0.clone())
                    .font(font(s.2))
                    .single_line()
                    .spans(vec![Span::new(s.1.start, s.1.end).bold()]),
            )
            .child(el().key("end").size(2.0, 2.0))
    }
    let mut rt = Runtime::new(
        (value.to_owned(), host, weight),
        measure,
        (16384.0, 28.0),
        Env::new(false, scale),
    );
    rt.frame(0.0);
    rt.find("end").map_or(f32::INFINITY, |(x, _)| x - 1.0)
}

fn title_weight(active: bool) -> f32 {
    if active { 600.0 } else { 400.0 }
}

pub(super) fn fitted_title(value: &str, room: f32, scale: f32, active: bool) -> String {
    let fits = |label: &str| text_advance(label, 0..0, scale, title_weight(active)).ceil() <= room;
    fit_label(value, room, fits)
}

fn fitted_address(value: &str, room: f32, scale: f32) -> (String, Option<std::ops::Range<usize>>) {
    let Some(host) = chrome::host(value) else {
        return (value.to_owned(), None);
    };
    // Never shape arbitrarily long credentials or paths while fitting a host.
    let fits = |text: &str, span| text.len() <= 4096 && advance(text, span, scale).ceil() + 2.0 <= room;
    if fits(&value[..host.end], host.clone()) {
        return (value.to_owned(), Some(host));
    }
    let name = &value[host];
    let mut starts: Vec<_> = lean_paint::graphemes(name).rev().take(1024).map(|(i, _)| i).collect();
    starts.reverse();
    let suffix = |i| format!("…{}", &name[i..]);
    let first = starts.partition_point(|&i| {
        if name.len() - i > 4096 {
            return true;
        }
        let label = suffix(i);
        !fits(&label, 0..label.len())
    });
    let Some(&start) = starts.get(first) else {
        return (String::new(), None);
    };
    let label = suffix(start);
    let len = label.len();
    (label, Some(0..len))
}

fn at(r: Rect) -> El {
    el().absolute(r.x, r.y).size(r.width, r.height)
}

fn action(e: El, zone: Zone, label: &str) -> El {
    e.key(format!("{zone:?}"))
        .label(label.to_owned())
        .role("button")
        .focusable(true)
        .on_press(move |s: &mut Scene| s.pressed = Some(zone))
}

fn view(s: &Scene, _: &mut Cx<Scene>) -> El {
    let c = s.colors;
    let root = el().key("chrome").w_full().h_full();
    let Content::Bar(b) = &s.content else {
        let rows = match &s.content {
            Content::List(rows) => rows,
            Content::Downloads(rows, german, width) => return downloads(root, rows, *german, c, *width),
            Content::Notice(lines) => {
                let mut panel = root.clip_rounded(6.0).fill(ink(PANEL));
                for (i, line) in lines.iter().enumerate() {
                    panel = panel.child(
                        text(line.clone())
                            .absolute(10.0, 6.0 + i as f32 * 17.0)
                            .font(font(400.0))
                            .color(ink(ON_NOTICE))
                            .single_line(),
                    );
                }
                return panel;
            }
            Content::Bar(_) => return root,
        };
        let t = Theme::new(c, false);
        let mut menu = root.clip_rounded(PANEL_RADIUS).fill(t.surface);
        for (i, (label, enabled, marked, value)) in rows.iter().enumerate() {
            let fg = if *marked {
                t.on_accent
            } else if *enabled {
                t.text
            } else {
                t.secondary
            };
            if *marked {
                let plate = el().absolute(0.0, i as f32 * ROW + 1.0).w_full().h(ROW - 2.0);
                menu = menu.child(plate.child(
                    row().w_full().h_full()
                        .child(el().w(MARK))
                        .child(el().h_full().grow(1.0).radius(PART_RADIUS).fill(t.accent))
                        .child(el().w(MARK)),
                ));
            }
            let mut item = row()
                .w_full()
                .h(ROW)
                .clip_rounded(0.0)
                .center_y()
                .absolute(0.0, i as f32 * ROW);
            item = item.child(el().w(INSET)).child(
                text(label.clone())
                    .font(font(400.0))
                    .color(fg)
                    .single_line()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0),
            );
            if let Some(value) = value {
                let default = matches!(value.as_str(), "Ask" | "Fragen");
                let color = if *marked {
                    fg
                } else if default {
                    t.secondary
                } else {
                    t.accent
                };
                item = item.child(
                    text(value.clone())
                        .font(font(if default { 400.0 } else { 600.0 }))
                        .color(color),
                );
            }
            menu = menu.child(item.child(el().w(INSET)));
        }
        return menu;
    };
    let t = Theme::new(c, b.private);
    let inactive = if b.private { ink(c.on_private) } else { t.text };
    let hover = ink(if b.private { c.private_hover } else { c.hover });
    let mut surface = root
        .fill(t.surface)
        .child(el().w_full().h(TABS).absolute(0.0, 0.0).fill(t.strip));
    let mut strip = at(b.viewport).clip_rounded(0.0);
    let dark = colors::is_dark(colors::pixel(c.surface));
    let face = if dark { ink(Color::rgb(59, 59, 63)) } else { t.surface };
    let edge = ink(if dark { Color::rgba(255, 255, 255, 36) } else { Color::rgba(0, 0, 0, 23) });
    let divider = if b.private { hover } else { edge };
    let mut previous_quiet = false;
    for tab in &b.tabs {
        let i = tab.index;
        let mut r = tab.bounds;
        r.x -= b.viewport.x;
        let fg = if tab.active { t.text } else if b.private { inactive } else { t.secondary };
        let label = tab.full_title.as_deref().unwrap_or(&tab.title);
        // Keep the entire slot interactive. Only the visible face is inset.
        let mut item = action(at(r), Zone::Tab(i), label)
            .role("tab")
            .radius(9.0)
            .focus_ring(2.0, -2.0, t.accent);
        if tab.active || tab.over {
            let plate = el().absolute(2.0, -1.0).size(r.width - 4.0, 26.0).radius(8.0);
            item = item.child(if tab.active {
                plate.fill(face).border(1.0, edge).shadow(1.0, 3.0, ink(Color::rgba(0, 0, 0, 32)))
            } else {
                plate.fill(hover)
            });
        } else if previous_quiet {
            item = item.child(el().absolute(0.0, 5.0).size(1.0, 14.0).fill(divider));
        }
        previous_quiet = !tab.active && !tab.over;
        if tab.room > 0.0 {
            let title = text(tab.title.clone())
                .font(font(title_weight(tab.active)))
                .single_line()
                .color(fg);
            item = item.child(
                row()
                    .absolute(if r.width == PINNED { (r.width - tab.room) / 2.0 } else { tab.inset }, 0.0)
                    .size(tab.room, 24.0)
                    .center()
                    .clip_rounded(0.0)
                    .child(title),
            );
        }
        strip = strip.child(item);
        if tab.signed {
            // The browser overlays the device-specific sound or capture mark.
            let sign = el().absolute(r.right() - 42.0, r.y).size(18.0, r.height);
            strip = strip.child(action(sign, Zone::Sound(i), "Sound"));
        }
        if tab.close {
            let zone = Zone::CloseTab(i);
            let hit = el().absolute(r.right() - 24.0, r.y).size(24.0, r.height);
            let close = action(hit, zone, "Close tab").radius(9.0).focus_ring(2.0, -3.0, t.accent);
            let mut mark = el().absolute(2.0, 5.0).size(16.0, 16.0).radius(5.0).center();
            if b.hover == Some(zone) {
                mark = mark.fill(if tab.active { ink(c.hover) } else { hover });
            }
            strip = strip.child(close.child(mark.child(icon(&glyphs::CLOSE, 16.0).color(fg))));
        }
    }
    surface = surface.child(strip);
    let f = b.field;
    let mut field = at(f).radius(6.0).fill(if b.focused { t.accent } else { t.field });
    if b.focused {
        field = field.child(
            el().absolute(2.0, 2.0)
                .size(f.width - 4.0, f.height - 4.0)
                .radius(4.0)
                .fill(t.surface),
        );
    }
    if let Some((value, host, width)) = &b.address {
        let mut label = text(value.clone())
            .font(font(400.0))
            .color(t.secondary)
            .w(*width)
            .single_line();
        if let Some(range) = host {
            label = label.spans(vec![Span::new(range.start, range.end).color(t.text).bold()]);
        }
        field = field.child(
            row()
                .absolute(URL_X + 14.0 - f.x, 0.0)
                .size(*width, f.height)
                .center_y()
                .clip_rounded(0.0)
                .child(label),
        );
    }
    surface = surface.child(field);
    for &(zone, rect, enabled) in &b.controls {
        let (glyph, name) = match zone {
            Zone::NewTab => (&glyphs::PLUS, "New tab"),
            Zone::SearchTabs => (&glyphs::CHEVRON_DOWN, "Search tabs"),
            Zone::Back => (&glyphs::CHEVRON_LEFT, "Back"),
            Zone::Forward => (&glyphs::CHEVRON_RIGHT, "Forward"),
            Zone::Reload if b.loading => (&glyphs::CLOSE, "Stop"),
            Zone::Reload => (&RELOAD, "Reload"),
            Zone::Site => (&glyphs::INFO, "Site permissions"),
            Zone::UrlBar => {
                surface = surface.child(action(at(rect), zone, "Address").role("textbox"));
                continue;
            }
            _ => continue,
        };
        let top = rect.y < TABS;
        let fg = if top {
            inactive
        } else if enabled {
            t.text
        } else {
            t.secondary
        };
        let size = if zone == Zone::NewTab { 19.0 } else { 16.0 };
        let mut button = at(rect).center().child(icon(glyph, size).color(fg));
        if top {
            button = button.radius(8.0).focus_ring(2.0, -1.0, t.accent);
        }
        if enabled {
            button = action(button, zone, name);
            if b.hover == Some(zone) {
                button = if top { button.fill(hover) } else { button.radius(6.0).fill(ink(c.hover)) };
            }
        }
        surface = surface.child(button);
    }
    surface.child(el().absolute(0.0, HEIGHT - 1.0).w_full().h(1.0).fill(t.line))
}

fn downloads(root: El, rows: &[Row], german: bool, colors: &Colors, panel: f32) -> El {
    let t = Theme::new(colors, false);
    let mut list = root.clip_rounded(PANEL_RADIUS).fill(t.surface);
    for (i, entry) in rows.iter().enumerate() {
        let y = i as f32 * LIST_ROW;
        let width = (act_rect(i, 0, &entry.acts, panel).x - 16.0).max(0.0);
        list = list
            .child(
                text(entry.name.clone())
                    .font(font(400.0))
                    .color(t.text)
                    .absolute(12.0, y + 6.0)
                    .w(width)
                    .single_line(),
            )
            .child(
                text(entry.status(german).to_owned())
                    .font(TextStyle::new(12.0, 400.0))
                    .color(t.secondary)
                    .absolute(12.0, y + 23.0)
                    .w(width)
                    .single_line(),
            );
        if let Some(fraction) = entry.part {
            list = list
                .child(el().absolute(12.0, y + 40.0).size(width, 3.0).fill(t.field))
                .child(
                    el().absolute(12.0, y + 40.0)
                        .size(width * fraction.clamp(0.0, 1.0), 3.0)
                        .fill(t.accent),
                );
        }
        for (k, act) in entry.acts.iter().enumerate() {
            list = list.child(
                at(act_rect(i, k, &entry.acts, panel))
                    .radius(PART_RADIUS)
                    .fill(t.field)
                    .center()
                    .child(
                        text(act.localized(german))
                            .font(TextStyle::new(12.0, 400.0))
                            .single_line()
                            .color(t.text),
                    ),
            );
        }
    }
    let folder = if german { "Ordner öffnen" } else { "Open folder" };
    list.child(
        text(folder)
            .absolute(12.0, list_size(rows.len(), panel).1 - 24.0)
            .font(font(400.0))
            .color(t.accent),
    )
}

static RELOAD: ::rune::Icon = ::rune::Icon {
    name: "leanium-reload",
    view: 16.0,
    body: r#"<path d="M13 6A5.4 5.4 0 1 0 13 10 M13 2.5V6H9.5" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

#[derive(Default)]
pub(super) struct Hosts {
    bar: Host,
    overlay: Host,
    failed: std::cell::Cell<bool>,
    #[cfg(test)]
    overlays: std::cell::Cell<usize>,
}

#[derive(Default)]
struct Host {
    runtime: RefCell<Option<Runtime<Scene>>>,
    viewport: std::cell::Cell<((u32, u32), f32)>,
}

impl Host {
    fn fit_titles(&self, tabs: &mut [chrome::Tab], pinned: usize, scale: f32) {
        // Hover and page repaints can reuse the previous frame's measurements.
        let slot = self.runtime.borrow();
        let previous = match slot.as_ref().map(|rt| &rt.state.content) {
            Some(Content::Bar(b)) if self.viewport.get().1 == scale => b.tabs.as_slice(),
            _ => &[],
        };
        for (i, tab) in tabs.iter_mut().enumerate().filter(|(_, t)| t.index >= pinned) {
            let shown = match previous.get(i) {
                Some(old) if old.active == tab.active && old.room == tab.room
                    && old.full_title.as_ref().unwrap_or(&old.title) == &tab.title => old.title.clone(),
                _ => fitted_title(&tab.title, tab.room, scale, tab.active),
            };
            if shown != tab.title {
                tab.full_title = Some(std::mem::replace(&mut tab.title, shown));
            }
        }
    }


    fn paint(&self, scene: Scene, size: (u32, u32), scale: f32) -> Option<Vec<u8>> {
        let (w, h) = size;
        if w == 0 || h == 0 || u64::from(w) * u64::from(h) > 4_194_304 {
            return None;
        }
        let viewport = (w as f32 / scale, h as f32 / scale);
        let dark = colors::is_dark(colors::pixel(scene.colors.surface));
        let mut slot = self.runtime.borrow_mut();
        // A state assignment and invalidate() can still capture the old keyed
        // subtree. Reuse a tree only for the exact inputs it was built from.
        if self.viewport.get() != (size, scale)
            || slot
                .as_ref()
                .is_none_or(|rt| !std::ptr::eq(rt.state.colors, scene.colors) || rt.state.content != scene.content)
        {
            let mut rt = Runtime::new(scene, view, viewport, Env::new(dark, scale));
            rt.frame(0.0);
            *slot = Some(rt);
            self.viewport.set((size, scale));
        }
        let rt = slot.as_mut()?;
        let pixels = rt.capture_subtree_pixels("chrome").ok()?;
        (pixels.size() == size).then(|| pixels.rgba())
    }
}

impl Toolbar {
    pub(super) fn report_fallback(&self, surface: &str) {
        if let Some(hosts) = &self.rune {
            if !hosts.failed.replace(true) {
                eprintln!("Rune capture failed for {surface}, using compatibility drawing");
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn checked_rune_overlays(&self) -> usize {
        let hosts = self.rune.as_ref().expect("window must use Rune");
        assert!(!hosts.failed.get(), "frame used compatibility drawing");
        assert!(hosts.bar.runtime.borrow().is_some(), "no Rune bar drawn");
        hosts.overlays.get()
    }

    pub(super) fn rune_list(
        &self,
        options: &[(String, bool)],
        marked: (usize, usize),
        rows: usize,
        width: f32,
        scale: f32,
    ) -> Option<(PageVec<u32>, (u32, u32))> {
        let items = options
            .iter()
            .enumerate()
            .skip(marked.1)
            .take(rows)
            .map(|(i, (label, enabled))| (label.clone(), *enabled, *enabled && i == marked.0, None))
            .collect();
        self.rune_menu(items, rows, width, scale)
    }

    pub(crate) fn rune_menu(
        &self,
        items: Vec<(String, bool, bool, Option<String>)>,
        rows: usize,
        width: f32,
        scale: f32,
    ) -> Option<(PageVec<u32>, (u32, u32))> {
        self.overlay(Content::List(items), (width, rows as f32 * ROW), scale)
    }

    pub(super) fn rune_downloads(&self, rows: &[Row], german: bool, scale: f32) -> Option<(PageVec<u32>, (u32, u32))> {
        let visible = &rows[..rows.len().min(LISTED)];
        let size = list_size(visible.len(), self.size.0 as f32 / scale);
        self.overlay(Content::Downloads(visible.to_vec(), german, size.0), size, scale)
    }

    pub(super) fn rune_notice(
        &self,
        lines: &[String],
        size: (f32, f32),
        scale: f32,
    ) -> Option<(PageVec<u32>, (u32, u32))> {
        self.overlay(Content::Notice(lines.to_vec()), size, scale)
    }

    fn overlay(&self, content: Content, (width, height): (f32, f32), scale: f32) -> Option<(PageVec<u32>, (u32, u32))> {
        let size = ((width * scale).ceil() as u32, (height * scale).ceil() as u32);
        let scene = Scene {
            colors: self.colors,
            content,
            pressed: None,
        };
        let hosts = self.rune.as_ref()?;
        let Some(mut rgba) = hosts.overlay.paint(scene, size, scale) else {
            self.report_fallback("overlay");
            return None;
        };
        #[cfg(test)]
        hosts.overlays.set(hosts.overlays.get() + 1);
        for px in rgba.chunks_exact_mut(4) {
            let a = u16::from(px[3]);
            for channel in &mut px[..3] {
                *channel = ((u16::from(*channel) * a + 127) / 255) as u8;
            }
        }
        Some((to_argb(&rgba), size))
    }

    pub(super) fn rune_bar(&self, s: &State, width: u32, scale: f32) -> Option<ImageId> {
        let w = width as f32 / scale;
        if s.asks.is_some() || w < 260.0 {
            return None;
        }
        let row = TabRow {
            tabs: s.tabs.len(),
            pinned: s.pinned,
        };
        let viewport = Rect::new(s.ends.left, 0.0, s.ends.limit(w) - s.ends.left, TABS);
        let end = w - 8.0 - BUTTON * (s.extensions.len() + s.downloads as usize + s.media as usize) as f32;
        let field = Rect::new(URL_X - 40.0, TABS + 6.0, end - URL_X + 40.0, 28.0);
        if field.width < 60.0 {
            return None;
        }
        let focused = s.find.map_or(s.focused, |f| f.focused);
        let mut controls = Vec::new();
        for (zone, on) in [
            (Zone::NewTab, true),
            (Zone::SearchTabs, true),
            (Zone::Back, s.back),
            (Zone::Forward, s.forward),
            (Zone::Reload, true),
            (Zone::Site, true),
            (Zone::UrlBar, true),
        ] {
            let mut r = place_of(zone, w, s.ends, row, s.downloads);
            if zone == Zone::UrlBar {
                r.width = end - URL_X;
            }
            controls.push((zone, r, on));
        }
        let address = if !focused && s.find.is_none() && !s.edit.text().is_empty() {
            let right = end
                - if s.star.is_some() && end - URL_X > STAR.1 {
                    STAR.0
                } else {
                    0.0
                };
            let room = self.address_details(s, right, |_, _, _| {});
            let (value, range) = fitted_address(s.edit.text(), room, scale);
            Some((value, range, room))
        } else {
            None
        };
        let host = &self.rune.as_ref()?.bar;
        let mut tabs = chrome::tabs(s, w);
        host.fit_titles(&mut tabs, s.pinned, scale);
        let bar = Bar {
            tabs,
            viewport,
            controls,
            field,
            address,
            focused,
            hover: s.hover,
            loading: s.loading,
            private: s.private,
        };
        let scene = Scene {
            colors: self.colors,
            content: Content::Bar(bar),
            pressed: None,
        };
        let h = (HEIGHT * scale).round() as u32;
        let rgba = host.paint(scene, (width, h), scale)?;
        self.images.add_premultiplied(width, h, rgba).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_tab_has_a_neutral_face_and_four_clear_corners() {
        let titles = ["Einstellungen".to_owned()];
        let edit = LineEdit::default();
        let state = chrome::sample(&titles, &edit);
        let mut bar = Toolbar::for_window();
        for dark in [false, true] {
            bar.colors = colors::of(dark);
            for scale in [1, 2] {
                let width = 480 * scale;
                bar.draw(&state, width as u32, scale as f32);
                let frame = bar.pixels();
                let pixel = |x: usize, y: usize| frame.pixels[scale * (y * width + x)];
                let strip = pixel(0, 0);
                let face = pixel(24, 18);
                assert_ne!(face, strip);
                assert_ne!(face, pixel(24, 5), "missing contour");
                let accent = if dark { 0xff6ca8ff } else { 0xff0a5fd6 };
                assert!(!(4..10).any(|y| pixel(100, y) == accent));
                for x in [4, 223] {
                    for y in [6, 32] {
                        assert_eq!(pixel(x, y), strip);
                    }
                }
                // Compare ink bounds, excluding the close control and the outline.
                let ink = |x| (9..28).any(|y| {
                    let red = (pixel(x, y) >> 16) & 255;
                    if dark { red > 160 } else { red < 120 }
                });
                let left = (12..198).find(|&x| ink(x)).unwrap();
                let right = (12..198).rfind(|&x| ink(x)).unwrap();
                assert!(((left + right) / 2).abs_diff(106) <= 3);
            }
        }
    }

    #[test]
    fn close_hover_is_inset_and_keeps_the_whole_hit_target() {
        let titles = ["Notizen".to_owned(), "Leseliste".to_owned()];
        let edit = LineEdit::default();
        let mut state = chrome::sample(&titles, &edit);
        let mut bar = Toolbar::for_window();
        let mut sample = |zone| {
            state.hover = Some(zone);
            bar.draw(&state, 540, 1.0);
            let pixels = bar.pixels();
            [pixels.pixels[10 * 540 + 432], pixels.pixels[18 * 540 + 425]]
        };
        let resting = sample(Zone::Tab(1));
        let over = sample(Zone::CloseTab(1));
        assert_eq!(resting[0], over[0]);
        assert_ne!(resting[1], over[1]);
        let mut slot = bar.rune.as_ref().unwrap().bar.runtime.borrow_mut();
        let rt = slot.as_mut().unwrap();
        for x in [421.0, 443.0] {
            rt.pointer_down(x, 20.0);
            rt.pointer_up(x, 20.0);
            rt.frame(0.0);
            assert_eq!(rt.state.pressed.take(), Some(Zone::CloseTab(1)));
        }
    }

    #[test]
    fn tab_titles_fit_whole_clusters_or_leave_an_empty_slot() {
        for active in [false, true] {
            for scale in [1.0, 2.0] {
                let width = |s: &str| text_advance(s, 0..0, scale, title_weight(active)).ceil();
                assert_eq!(fitted_title("短", width("短"), scale, active), "短");
                assert_eq!(fitted_title("Downloads", 1.0, scale, active), "");
                assert_eq!(fitted_title("Downloads", width("…"), scale, active), "…");
                for cluster in ["é", "👩‍💻"] {
                    let title = format!("{cluster}WWWWWW");
                    let expected = format!("{cluster}…");
                    assert_eq!(fitted_title(&title, width(&expected), scale, active), expected);
                }
            }
        }
    }

    #[test]
    fn narrow_inactive_titles_end_in_a_visible_ellipsis_without_hover_reflow() {
        let titles = vec!["We\u{301}ite Überschrift für Downloads".to_owned(); 32];
        let edit = LineEdit::default();
        let mut state = chrome::sample(&titles, &edit);
        let mut bar = Toolbar::for_window();
        for scale in [1.0, 2.0] {
            let mut quiet = Vec::new();
            for hover in [None, Some(Zone::Tab(1))] {
                state.hover = hover;
                bar.draw(&state, (360.0 * scale) as u32, scale);
                let slot = bar.rune.as_ref().unwrap().bar.runtime.borrow();
                let Content::Bar(b) = &slot.as_ref().unwrap().state.content else { panic!() };
                let labels: Vec<_> = b.tabs.iter().filter(|t| !t.active).map(|t| {
                    assert_eq!(t.full_title.as_ref(), Some(&titles[t.index]));
                    let prefix = t.title.strip_suffix('…').expect("inactive title clipped without ellipsis");
                    assert!(!prefix.is_empty() && titles[t.index].starts_with(prefix));
                    assert!(lean_paint::graphemes(&titles[t.index]).any(|(i, _)| i == prefix.len()));
                    assert!(advance(&t.title, 0..0, scale) <= t.room);
                    t.title.clone()
                }).collect();
                assert!(labels.len() >= 2);
                if hover.is_none() { quiet = labels } else { assert_eq!(quiet, labels) }
            }
        }
    }

    #[test]
    fn cpu_frames_and_rune_presses_match_the_window() {
        let titles: Vec<_> = (0..32).map(|i| format!("Lange Überschrift mit Umlauten {i}")).collect();
        let mut edit = LineEdit::default();
        edit.set("https://server.example.org/path?query");
        let mut s = chrome::sample(&titles, &edit);
        let mut bar = Toolbar::for_window();
        for width in [360, 480, 940, 1280] {
            for dark in [false, true] {
                bar.colors = colors::of(dark);
                for private in [false, true] {
                    s.private = private;
                    for scale in [1.0, 2.0] {
                        let px = (width as f32 * scale) as u32;
                        let id = bar
                            .rune_bar(&s, px, scale)
                            .expect("Rune must rasterize without fallback");
                        bar.images.remove(id);
                        bar.draw(&s, px, scale);
                        let strip = if private {
                            colors::pixel(bar.colors.private)
                        } else if dark {
                            0xff1b1b1d
                        } else {
                            0xffececec
                        };
                        assert_eq!(bar.pixels().pixels[0], strip);
                        let mut host = bar.rune.as_ref().unwrap().bar.runtime.borrow_mut();
                        let rt = host.as_mut().unwrap();
                        assert!(rt.find("CloseTab(1)").is_none());
                        for zone in [
                            Zone::Tab(1),
                            Zone::CloseTab(0),
                            Zone::NewTab,
                            Zone::SearchTabs,
                            Zone::Back,
                            Zone::Forward,
                            Zone::Reload,
                            Zone::Site,
                            Zone::UrlBar,
                        ] {
                            let (x, y) = rt.find(&format!("{zone:?}")).unwrap();
                            assert_eq!(zone_at(width as f32, s.ends, titles.len(), x, y), Some(zone));
                            rt.pointer_down(x, y);
                            rt.pointer_up(x, y);
                            rt.frame(0.0);
                            assert_eq!(rt.state.pressed.take(), Some(zone));
                        }
                    }
                }
            }
        }
        s.focused = true;
        s.hover = Some(Zone::Tab(1));
        s.loading = true;
        bar.draw(&s, 940, 1.0);
        assert!(bar.pixels().pixels.contains(&0xff6ca8ff));
        let menu = [("Fragen".into(), true), ("✓ Blockieren".into(), true)];
        let (pixels, size) = bar.rune_list(&menu, (1, 0), 2, 280.0, 1.0).unwrap();
        assert_eq!(size, (280, 2 * ROW as u32));
        assert!(pixels.contains(&0xff6ca8ff));
        let download = Row {
            name: "Leseliste.pdf".into(),
            state: "Paused".into(),
            part: Some(0.5),
            acts: vec![Act::Resume, Act::Cancel],
        };
        let (pixels, size) = bar.rune_downloads(&[download], true, 1.0).unwrap();
        assert_eq!(size, (380, 78));
        assert!(pixels.contains(&0xff6ca8ff));
        assert!(bar.rune_notice(&["Offline".into()], (100.0, 29.0), 1.0).is_some());
    }
}

#[cfg(test)]
mod regressions {
    use super::*;

    #[test]
    fn same_size_repaints_without_reusing_private_or_focused_pixels() {
        let titles = ["Übung 東京".to_owned()];
        let edit = LineEdit::default();
        let mut state = chrome::sample(&titles, &edit);
        let mut bar = Toolbar::for_window();
        for (dark, private) in [
            (false, false),
            (false, true),
            (true, true),
            (true, false),
            (false, false),
        ] {
            bar.colors = colors::of(dark);
            state.private = private;
            state.focused = private;
            bar.draw(&state, 480, 1.0);
            let mut slot = bar.rune.as_ref().unwrap().bar.runtime.borrow_mut();
            let rt = slot.as_mut().unwrap();
            assert!(matches!(&rt.state.content, Content::Bar(b) if b.private == private && b.focused == private));
            let raw = rt.capture_subtree_pixels("chrome").unwrap().rgba();
            let expected = if private {
                colors::pixel(bar.colors.private)
            } else if dark {
                0xff1b1b1d
            } else {
                0xffececec
            };
            assert_eq!(to_argb(&raw)[0], expected, "raw dark={dark} private={private}");
            assert_eq!(bar.pixels().pixels[0], expected);
            let focus = if dark { 0xff6ca8ff } else { 0xff0a5fd6 };
            assert_eq!(bar.pixels().pixels[40 * 480 + 200] == focus, private);
        }
    }

    #[test]
    fn pinned_initial_and_adjacent_sound_and_close() {
        let titles = vec!["Überprüfung".to_owned(); 32];
        let edit = LineEdit::default();
        let mut s = chrome::sample(&titles, &edit);
        s.pinned = 1;
        s.active = 1;
        s.sounds = &[Sound::None, Sound::Muted];
        let mut bar = Toolbar::for_window();
        bar.draw(&s, 360, 1.0);
        let mut slot = bar.rune.as_ref().unwrap().bar.runtime.borrow_mut();
        let rt = slot.as_mut().unwrap();
        let Content::Bar(b) = &rt.state.content else { panic!() };
        assert_eq!(b.tabs[0].title, "Ü");
        assert!(rt.find("CloseTab(0)").is_none());
        for zone in [Zone::Sound(1), Zone::CloseTab(1)] {
            let (x, y) = rt.find(&format!("{zone:?}")).unwrap();
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(0.0);
            assert_eq!(rt.state.pressed.take(), Some(zone));
        }
    }

    #[test]
    fn download_clip_and_hits() {
        let rows = [Row {
            name: "Langer Dateiname.pdf".into(),
            state: "Saved".into(),
            part: None,
            acts: vec![Act::Open, Act::Reveal, Act::Remove],
        }];
        let mut bar = Toolbar::for_window();
        bar.draw(&chrome::sample(&[], &LineEdit::default()), 360, 1.0);
        let (pixels, size) = bar.rune_downloads(&rows, true, 1.0).unwrap();
        let mut clip = PanelClip::default();
        clip.record(&pixels, size, 1.0);
        assert!(size.0 <= 360, "{size:?}");
        for (i, &act) in rows[0].acts.iter().enumerate() {
            let r = act_rect(0, i, &rows[0].acts, size.0 as f32);
            assert!(r.right() <= size.0 as f32);
            assert_eq!(list_part(&clip, &rows, r.x, r.y, size.0 as f32), Some(ListPart::Act(0, act)));
            assert_eq!(list_part(&clip, &rows, r.right(), r.y, size.0 as f32), None);
        }
        assert_eq!(list_part(&clip, &rows, 10.0, 78.0, size.0 as f32), None);
    }

    #[test]
    fn actual_bold_rune_advance_fits() {
        for scale in [1.0, 2.0] {
            for name in ["mmmmmmmmmm.", "iiiiiiiiii.", "bücher."] {
                let url = format!("https://{}example.org/path", name.repeat(16));
                let (shown, range) = fitted_address(&url, 130.0, scale);
                assert!(shown.starts_with('…') && shown.ends_with("example.org"), "{shown}");
                let measured = advance(&shown, range.unwrap(), scale);
                assert!((70.0..=130.0).contains(&measured), "{shown} {measured}");
            }
        }
    }

    #[test]
    fn different_host_end_changes_narrow_field_pixels() {
        let mut bar = Toolbar::for_window();
        let mut render = |suffix: &str| {
            let mut edit = LineEdit::default();
            edit.set(&format!("https://{}example.{suffix}/path", "mmmmmmmmmm.".repeat(15)));
            bar.draw(&chrome::sample(&[], &edit), 360, 1.0);
            bar.pixels()
                .pixels
                .chunks(360)
                .skip(42)
                .take(24)
                .flat_map(|line| line[150..310].iter().copied())
                .collect::<Vec<_>>()
        };
        let a = render("org");
        let b = render("orn");
        assert!(a.iter().zip(b).filter(|(x, y)| **x != *y).count() > 5);
    }
}
