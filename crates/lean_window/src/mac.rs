//! Carries out what macOS asked of the window (`lean_sys::AppEvent`).

use std::time::Instant;

use lean_sys::AppEvent;
use lean_window::input::{Key, Mods};
use lean_window::Browser;
use winit::window::Window;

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
