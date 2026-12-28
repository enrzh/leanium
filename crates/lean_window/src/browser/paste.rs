//! Only the pasteboard snapshot belongs on the window thread.
use super::{Browser, Command, Key, Mods, PageId, Waker};
use std::sync::{mpsc, OnceLock};
use std::time::Instant;

type Work = Box<dyn FnOnce() + Send>;

fn submit(work: Work) -> bool {
    // At most one snapshot waiting behind a slow read, across all windows.
    static QUEUE: OnceLock<mpsc::SyncSender<Work>> = OnceLock::new();
    let queue = QUEUE.get_or_init(|| {
        let (send, receive) = mpsc::sync_channel::<Work>(1);
        let _ = std::thread::Builder::new()
            .name("paste".into())
            .spawn(move || {
                for run in receive {
                    run();
                }
            });
        send
    });
    queue.try_send(work).is_ok()
}

pub(super) struct Pending {
    page: PageId,
    since: Instant,
    pressed: Option<Key>,
    up: Option<Command>,
    ready: mpsc::Receiver<Command>,
}

impl Pending {
    fn start(
        page: PageId,
        since: Instant,
        pressed: Option<Key>,
        wake: Waker,
        work: impl FnOnce() -> Command + Send + 'static,
    ) -> Option<Self> {
        let (send, ready) = mpsc::sync_channel(1);
        submit(Box::new(lean_sys::same_job(move || {
            if send.send(work()).is_ok() {
                wake();
            }
        })))
        .then_some(Self {
            page,
            since,
            pressed,
            ready,
            up: None,
        })
    }

    pub(super) fn release(&mut self, page: PageId, pressed: &Key, key: &Key, mods: Mods) -> bool {
        if self.page != page || self.pressed.as_ref() != Some(pressed) {
            return false;
        }
        self.up = Some(Command::Key {
            key: key.clone(),
            mods,
            down: false,
            paste: None,
        });
        true
    }

    fn accepts(&self, page: PageId, since: Instant) -> bool {
        self.page == page && self.since == since
    }
}

impl Browser {
    pub(super) fn start_paste(
        &mut self,
        page: PageId,
        item: lean_sys::PasteFormats,
        key: Key,
        mods: Mods,
    ) -> bool {
        if self.paste.is_some() {
            return false;
        }
        self.paste = Pending::start(
            page,
            self.in_front_since,
            Some(key.clone()),
            self.waker.clone(),
            move || crate::clipboard::prepare(item, key, mods),
        );
        self.paste.is_some()
    }

    pub(super) fn read_rich(&mut self, page: PageId, number: u32) {
        if self.paste.is_none() {
            if let Some(item) = self
                .options
                .pasteboard
                .as_ref()
                .and_then(|b| b.snapshot(false))
            {
                self.paste = Pending::start(
                    page,
                    self.in_front_since,
                    None,
                    self.waker.clone(),
                    move || Command::Permission {
                        number,
                        answer: lean_shell::clipboard::answer(item),
                    },
                );
                if self.paste.is_some() {
                    return;
                }
            }
        }
        self.answer_wish(self.active, false, number, None);
    }

    pub(super) fn tend_paste(&mut self) {
        let Some(pending) = self.paste.take() else {
            return;
        };
        let command = match pending.ready.try_recv() {
            Ok(command) => command,
            Err(mpsc::TryRecvError::Empty) => {
                self.paste = Some(pending);
                return;
            }
            Err(_) => return,
        };
        let allowed = self.in_front
            && !self.loading()
            && !self.in_field()
            && !self.is_covered()
            && self
                .shown()
                .is_some_and(|s| pending.accepts(s.page.id, self.in_front_since));
        if !allowed {
            if let Command::Permission { number, .. } = command {
                if let Some(index) = self
                    .tabs
                    .iter()
                    .position(|t| t.shown.as_ref().is_some_and(|s| s.page.id == pending.page))
                {
                    self.answer_wish(index, false, number, None);
                }
            }
            return;
        }
        if let Some(s) = self.shown_mut() {
            s.acting = s.page.send(command);
            if let Some(up) = pending.up {
                s.page.send(up);
            }
        }
    }
}

#[test]
fn processed_paste_is_bound_to_the_original_page_and_focus() {
    let now = Instant::now();
    let ui = std::thread::current().id();
    let key = Key::Text("v".into());
    let mut pending = Pending::start(
        1,
        now,
        Some(key.clone()),
        std::sync::Arc::new(|| {}),
        move || {
            assert_ne!(ui, std::thread::current().id());
            Command::Permission {
                number: 7,
                answer: None,
            }
        },
    )
    .unwrap();
    assert!(pending.release(1, &key, &key, Mods::default()));
    assert!(pending
        .ready
        .recv_timeout(std::time::Duration::from_secs(5))
        .is_ok());
    assert!(pending.accepts(1, now));
    assert!(!pending.accepts(2, now));
    assert!(!pending.accepts(1, now + std::time::Duration::from_secs(1)));
}
