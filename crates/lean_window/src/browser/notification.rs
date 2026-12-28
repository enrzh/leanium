//! Clicks belong to a live document. Its inbox moves with it to another
//! window and is dropped with it, even on a same-origin reload.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use super::permissions::Notifier;
use super::Browser;

#[derive(Default)]
pub(super) struct Inbox(Vec<(u32, Arc<AtomicBool>)>);

impl Inbox {
    pub(super) fn deliver(&mut self, number: u32, notifier: Notifier, words: [String; 3]) -> String {
        #[cfg(target_os = "macos")]
        if Notifier::of_system().is_some_and(|system| Arc::ptr_eq(&system.0, &notifier.0)) {
            let copy = words.clone();
            let fallback = Arc::new(move || (notifier.0)(&copy[0], &copy[1], &copy[2]));
            if let Some(flag) = lean_sys::notify(words, fallback) {
                if self.0.len() >= 64 {
                    self.0.remove(0);
                }
                self.0.push((number, flag));
                return "\x01notice".into();
            }
            return String::new();
        }
        let _ = number;
        (notifier.0)(&words[0], &words[1], &words[2]);
        String::new()
    }

    fn clicked(&mut self) -> Option<u32> {
        let index = self.0.iter().position(|(_, flag)| flag.load(Ordering::Acquire))?;
        Some(self.0.remove(index).0)
    }
}

impl Browser {
    /// Handles a system notification click. The owning window should come forward.
    pub fn open_notification(&mut self, now: Instant) -> bool {
        let clicked = self.tabs.iter_mut().enumerate().find_map(|(index, t)| Some((index, t.shown.as_mut()?.live.notifications.clicked()?)));
        let Some((index, number)) = clicked else { return false };
        self.select_tab(index, now);
        self.answer_wish(index, false, number, Some("\x01click".into()));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notification_answers_use_the_same_geometry_in_both_languages() {
        let mut wish = crate::ui::WishState { german: true, origin: String::new(), wants: String::new(), short: String::new() };
        let german = wish.answers(640.0);
        wish.german = false;
        let english = wish.answers(640.0);
        assert_eq!(german.map(|a| a.1), ["Erlauben", "Blockieren"]);
        assert_eq!(english.map(|a| a.1), ["Allow", "Block"]);
        assert_eq!(german.map(|a| (a.0, a.2, a.3)), english.map(|a| (a.0, a.2, a.3)));
    }

    #[test]
    fn only_the_clicked_notification_follows_the_document() {
        let flag = Arc::new(AtomicBool::new(false));
        let mut inbox = Inbox(vec![(1, Arc::default()), (2, flag.clone())]);
        let mut moved = std::mem::take(&mut inbox);
        flag.store(true, Ordering::Release);
        assert_eq!(inbox.clicked(), None);
        assert_eq!(moved.clicked(), Some(2));
        assert_eq!(moved.clicked(), None);
    }
}
