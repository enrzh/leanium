//! What macOS has of its own around a window: its buttons, its readers and the menus.

use std::time::Instant;

use lean_sys::{RowAction, TitleButtons, WindowReader};
use lean_window::input::{Key, Mods};
use lean_window::{Browser, ReaderWish};
use winit::event_loop::EventLoopProxy;
use winit::window::Window;

/// Tells VoiceOver and the like what is in the window, from the moment they ask.
pub struct Reader(WindowReader, Option<(u64, lean_ipc::favor::ServiceText)>);

impl Reader {
    /// For a window that was not shown yet.
    pub fn new(window: &Window, proxy: EventLoopProxy<crate::Wake>) -> Option<Reader> {
        let wake = move || {
            // Fails only when the event loop has ended.
            let _ = proxy.send_event(crate::Wake);
        };
        let reader = WindowReader::new(window, wake);
        if reader.is_none() {
            eprintln!("leanium-window: VoiceOver will not find what is in the window");
        }
        reader.map(|reader| Reader(reader, None))
    }

    /// The window has the keyboard, or not.
    pub fn set_focused(&mut self, on: bool) {
        self.0.set_focused(on);
    }

    /// Does what was asked for, and tells what is new. Returns false if the window is to be
    /// closed.
    pub fn serve(&mut self, browser: &mut Browser, now: Instant) -> bool {
        let selected = browser.service_selection();
        if self.1 != selected {
            let (text, editable) = selected.as_ref().map_or(("", false), |(_, s)| (s.text.as_str(), s.field.is_some()));
            self.0.service_selection(text, editable);
            self.1 = selected;
        }
        if let (Some(text), Some(old)) = (self.0.service_reply(), self.1.as_ref()) {
            browser.service_replace(old.clone(), text, now);
        }
        if !self.0.is_asked() {
            return true;
        }
        browser.read_aloud(true);
        for request in self.0.take_wanted() {
            match lean_window::wanted(&request) {
                Some((part, ReaderWish::Touch(touch))) if !browser.reader_wants(part, touch, now) => return false,
                Some((part, ReaderWish::Enter(text))) => browser.reader_enters(part, &text, now),
                _ => {}
            }
        }
        if let Some(reading) = browser.take_reading() {
            self.0.tell(reading.update());
        }
        true
    }
}

/// Has the tabs beside the buttons of the window, or alone in the row where those are gone.
/// `scale` is how many pixels a CSS px has.
pub fn fit_row(browser: &mut Browser, window: &Window, buttons: Option<&TitleButtons>, scale: f32) {
    let Some(buttons) = buttons else { return };
    if window.fullscreen().is_some() {
        return browser.set_title_row(None);
    }
    buttons.place();
    let by = (window.scale_factor() / f64::from(scale)) as f32;
    let (left, right) = buttons.taken();
    browser.set_title_row(Some((left as f32 * by, right as f32 * by)));
}

/// How many points the window shows everything further down, so that the menu bar does not cover
/// the tabs. A page that fills the screen has none, and stays where it is.
pub fn room_for_menus(browser: &Browser, window: &Window, was: f64) -> f64 {
    if window.fullscreen().is_none() || browser.fullscreen().is_some() || !window.has_focus() {
        return 0.0;
    }
    let by = window.scale_factor();
    let rows = f64::from(browser.page_area().y) / by;
    // On whole pixels.
    (lean_sys::covered_by_menu_bar(window, was, rows) * by).ceil() / by
}

/// The primary button went down on a free place of the row: it moves the window, and twice does
/// what the user has set in the system.
pub fn press_row(window: &Window) {
    if lean_sys::click_count() < 2 {
        // Fails only if there is nothing to follow.
        let _ = window.drag_window();
        return;
    }
    match lean_sys::double_click_action() {
        RowAction::Zoom => window.set_maximized(!window.is_maximized()),
        RowAction::Minimize => window.set_minimized(true),
        RowAction::None => {}
    }
}

/// A shortcut of a menu, as if typed, so that a page hears of it as before. The release of a real
/// key comes from the window. Returns false if the window is to be closed.
pub fn shortcut(browser: &mut Browser, key: char, shift: bool, now: Instant) -> bool {
    let mods = Mods { meta: true, shift, ..Mods::default() };
    let key = if shift { key.to_ascii_uppercase() } else { key };
    browser.key(&Key::Text(key.to_string()), mods, now)
}
