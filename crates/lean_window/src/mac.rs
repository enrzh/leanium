//! Carries out what macOS asked of the window (`lean_sys::AppEvent`).

use std::time::Instant;

use lean_sys::{AppEvent, RowAction, TitleButtons, WindowReader};
use lean_window::input::{Key, Mods};
use lean_window::Browser;
use winit::event_loop::EventLoopProxy;
use winit::window::Window;

/// Tells VoiceOver and the like what is in the window, from the moment they ask.
pub struct Reader(WindowReader);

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
        reader.map(Reader)
    }

    /// The window has the keyboard, or not.
    pub fn set_focused(&mut self, on: bool) {
        self.0.set_focused(on);
    }

    /// Does what was asked for, and tells what is new. Returns false if the window is to be
    /// closed.
    pub fn serve(&mut self, browser: &mut Browser, now: Instant) -> bool {
        if !self.0.is_asked() {
            return true;
        }
        browser.read_aloud(true);
        for request in self.0.take_wanted() {
            if let Some((part, touch)) = lean_window::wanted(&request) {
                if !browser.reader_wants(part, touch, now) {
                    return false;
                }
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

/// Does what has come in. Returns false if the window is to be closed.
pub fn serve(browser: &mut Browser, window: &Window, now: Instant) -> bool {
    for event in lean_sys::take_app_events() {
        match event {
            AppEvent::Open(url) => {
                browser.leave_fullscreen();
                browser.open_tab(&url, false, now);
                window.set_minimized(false);
                window.focus_window();
            }
            AppEvent::Quit => {
                if browser.may_close(now) {
                    return false;
                }
                // A page is asked, and may ask the user.
                window.set_minimized(false);
                window.focus_window();
            }
            AppEvent::Shortcut { key, shift } => {
                let mods = Mods {
                    meta: true,
                    shift,
                    ..Mods::default()
                };
                let key = if shift { key.to_ascii_uppercase() } else { key };
                // As if typed, so that a page hears of it as before. The release
                // of a real key comes from the window.
                if !browser.key(&Key::Text(key.to_string()), mods, now) {
                    return false;
                }
            }
        }
    }
    true
}
