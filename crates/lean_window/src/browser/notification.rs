//! Clicks belong to a live document. Its inbox moves with it to another
//! window and is dropped with it, even on a same-origin reload.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use super::permissions::Notifier;
use super::Browser;

#[derive(Default)]
struct Notice {
    number: u32,
    result: Arc<std::sync::OnceLock<bool>>,
    shown: bool,
    click: Arc<AtomicBool>,
    cancel: Option<Box<dyn Fn() + Send + Sync>>,
}

#[derive(Default)]
pub(super) struct Inbox(Vec<Notice>);

impl Inbox {
    pub(super) fn deliver(
        &mut self,
        number: u32,
        notifier: Notifier,
        words: [String; 3],
    ) -> Option<Option<String>> {
        #[cfg(target_os = "macos")]
        if Notifier::of_system().is_some_and(|system| Arc::ptr_eq(&system.0, &notifier.0)) {
            if self.0.len() >= 64 {
                let Some(old) = self.0.iter().find(|n| n.shown).map(|n| n.number) else {
                    return Some(None);
                };
                self.close(old);
            }
            let mut notice = Notice {
                number,
                ..Default::default()
            };
            notice.cancel = lean_sys::notify(words, &notice.click, notice.result.clone());
            if notice.cancel.is_none() {
                return Some(None);
            }
            self.0.push(notice);
            return None;
        }
        let _ = number;
        (notifier.0)(&words[0], &words[1], &words[2]);
        Some(Some(String::new()))
    }

    pub(super) fn close(&mut self, number: u32) {
        if let Some(i) = self.0.iter().position(|n| n.number == number) {
            if let Some(cancel) = self.0.remove(i).cancel {
                cancel();
            }
        }
    }

    fn answers(&mut self, mut answer: impl FnMut(u32, Option<String>)) {
        self.0.retain_mut(|n| {
            if n.shown {
                return true;
            }
            let Some(&ok) = n.result.get() else {
                return true;
            };
            n.shown = ok;
            answer(n.number, ok.then(|| "\x01notice".into()));
            ok
        });
    }

    fn clicked(&mut self) -> Option<u32> {
        let index = self
            .0
            .iter()
            .position(|n| n.shown && n.click.load(Ordering::Acquire))?;
        Some(self.0.remove(index).number)
    }
}

impl Browser {
    pub(super) fn tend_notifications(&mut self) {
        for t in &mut self.tabs {
            let shown = t.shown.as_mut().map(|s| (&s.page, &mut s.live));
            let loading = t.loading.as_mut().map(|l| (&l.page, &mut l.live));
            for (page, live) in shown.into_iter().chain(loading) {
                live.notifications.answers(|number, answer| {
                    page.send(lean_shell::session::Command::Permission { number, answer });
                });
            }
        }
    }

    /// Handles a system notification click. The owning window should come forward.
    pub fn open_notification(&mut self, now: Instant) -> bool {
        let clicked =
            self.tabs.iter_mut().enumerate().find_map(|(index, t)| {
                Some((index, t.shown.as_mut()?.live.notifications.clicked()?))
            });
        let Some((index, number)) = clicked else {
            return false;
        };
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
        let mut wish = crate::ui::WishState {
            german: true,
            origin: String::new(),
            wants: String::new(),
            short: String::new(),
        };
        let german = wish.answers(640.0);
        wish.german = false;
        let english = wish.answers(640.0);
        assert_eq!(german.map(|a| a.1), ["Erlauben", "Blockieren"]);
        assert_eq!(english.map(|a| a.1), ["Allow", "Block"]);
        assert_eq!(
            german.map(|a| (a.0, a.2, a.3)),
            english.map(|a| (a.0, a.2, a.3))
        );
    }

    #[test]
    fn wait_for_native_completion_and_report_errors_once() {
        let mut inbox = Inbox(vec![
            Notice::default(),
            Notice {
                number: 1,
                ..Default::default()
            },
        ]);
        inbox.answers(|_, _| panic!("premature show"));
        inbox.0[0].result.set(false).unwrap();
        inbox.0[1].result.set(true).unwrap();
        let mut answers = vec![];
        inbox.answers(|id, result| answers.push((id, result)));
        assert_eq!(answers, [(0, None), (1, Some("\x01notice".into()))]);
        inbox.answers(|_, _| panic!("duplicate answer"));
    }

    #[test]
    fn closing_removes_pending_and_delivered_routes() {
        for shown in [false, true] {
            let closed = Arc::new(AtomicBool::new(false));
            let flag = closed.clone();
            let cancel = Some(Box::new(move || flag.store(true, Ordering::Release))
                as Box<dyn Fn() + Send + Sync>);
            let mut inbox = Inbox(vec![Notice {
                shown,
                cancel,
                ..Default::default()
            }]);
            inbox.0[0].click.store(true, Ordering::Release);
            inbox.close(0);
            assert!(closed.load(Ordering::Acquire));
            assert_eq!(inbox.clicked(), None);
            assert!(inbox.0.is_empty());
        }
    }

    #[test]
    fn only_the_clicked_notification_follows_the_document() {
        let flag = Arc::new(AtomicBool::new(false));
        let mut inbox = Inbox(vec![Notice {
            number: 2,
            click: flag.clone(),
            shown: true,
            ..Default::default()
        }]);
        let mut moved = std::mem::take(&mut inbox);
        flag.store(true, Ordering::Release);
        assert_eq!(inbox.clicked(), None);
        assert_eq!(moved.clicked(), Some(2));
        assert_eq!(moved.clicked(), None);
    }
}
