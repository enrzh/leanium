//! Service workers run outside the UI thread. Only the window showing the
//! named document may act on it. Loads own their reply until commit or drop.
//! System text Services may replace only the original selection.
use super::{Browser, Kind, Navigation, Shared, Waker};
use crate::ext::host::Notice;
use lean_ipc::favor::{ServiceText, SERVICE_LIMIT};
use lean_shell::{security::Permission, session::Command, ServiceWindows, WindowAction};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

type Complete = Box<dyn FnOnce(Option<String>) + Send>;

#[derive(Default)]
pub(super) struct Reply(Option<Complete>);

impl Reply {
    pub(super) fn finish(mut self, client: Option<&str>) {
        if let Some(done) = self.0.take() {
            done(client.map(str::to_owned));
        }
    }
}

impl Drop for Reply {
    fn drop(&mut self) {
        if let Some(done) = self.0.take() {
            done(None);
        }
    }
}

enum Job {
    Card(Notice, Box<dyn FnOnce() + Send>),
    Action(WindowAction, Reply),
}

#[derive(Default)]
struct Queue {
    jobs: Vec<(Instant, Job)>,
    notices: Vec<Instant>,
    last: u64,
}

pub(super) struct Windows {
    shared: Weak<Shared>,
    wake: Waker,
    queue: Mutex<Queue>,
}

impl Windows {
    pub(super) fn install(shared: &Arc<Shared>, wake: Waker) -> Arc<Self> {
        let windows = Arc::new(Self {
            shared: Arc::downgrade(shared),
            wake,
            queue: Mutex::default(),
        });
        lean_shell::service_windows(&shared.client, windows.clone());
        windows
    }

    fn enqueue(&self, mut job: Job) -> bool {
        let now = Instant::now();
        let mut queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        if queue.jobs.len() >= 64 {
            return false;
        }
        if let Job::Card(notice, _) = &mut job {
            queue
                .notices
                .retain(|at| now.saturating_duration_since(*at) < Duration::from_secs(60));
            if queue.notices.len() >= 10 {
                return false;
            }
            queue.notices.push(now);
            queue.last = queue.last.wrapping_add(1);
            notice.id = queue.last.to_string();
        }
        queue.jobs.push((now + Duration::from_secs(5), job));
        drop(queue);
        (self.wake)();
        true
    }

    pub(super) fn wake_at(&self) -> Option<Instant> {
        self.queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .jobs
            .first()
            .map(|j| j.0)
    }
}

impl ServiceWindows for Windows {
    fn show(&self, origin: &str, title: &str, body: &str, click: Box<dyn FnOnce() + Send>) -> bool {
        if !self
            .shared
            .upgrade()
            .is_some_and(|s| s.notifications(origin) == Permission::Granted)
        {
            return false;
        }
        let notice = Notice {
            extension: String::new(),
            id: String::new(),
            name: origin.into(),
            title: title.into(),
            body: body.into(),
            buttons: Vec::new(),
            stays: false,
        };
        self.enqueue(Job::Card(notice, click))
    }

    fn request(&self, action: WindowAction, complete: Complete) {
        self.enqueue(Job::Action(action, Reply(Some(complete))));
    }
}

impl Browser {
    /// A notification click asked the native window to come forward.
    pub fn take_service_focus(&mut self) -> bool {
        std::mem::take(&mut self.service_focus)
    }

    fn service_tab(&self, id: &str) -> Option<usize> {
        self.tabs
            .iter()
            .position(|t| t.shown.as_ref().and_then(|s| s.page.service_client()) == Some(id))
    }

    pub(super) fn tend_services(&mut self, now: Instant) {
        let front = self.house.front(self.window);
        let jobs: Vec<_> = {
            let mut queue = self
                .house
                .services
                .queue
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let take = |(until, job): &mut (Instant, Job)| {
                *until <= now
                    || match job {
                        Job::Action(
                            WindowAction::Focus(id) | WindowAction::Navigate(id, ..),
                            _,
                        ) => self.service_tab(id).is_some(),
                        _ => front,
                    }
            };
            queue.jobs.extract_if(.., take).collect()
        };
        for (until, job) in jobs {
            if until <= now {
                continue;
            }
            match job {
                Job::Card(notice, click) => {
                    if self.shared.notifications(&notice.name) == Permission::Granted {
                        self.add_card(notice, now, Some(click));
                    }
                }
                Job::Action(WindowAction::Focus(id), reply) => {
                    if let Some(index) = self.service_tab(&id) {
                        self.select_tab(index, now);
                        self.service_focus = true;
                        reply.finish(Some(&id));
                    }
                }
                Job::Action(WindowAction::Navigate(id, url, by), reply) => {
                    if let Some(index) = self.service_tab(&id).filter(|&i| {
                        self.tabs[i].loading.is_none() && self.tabs[i].leaving.is_none()
                    }) {
                        let mut to = Navigation::to(url);
                        to.initiator = Some(by);
                        self.load_for_service(index, to, Kind::New, now, reply);
                    }
                }
                Job::Action(WindowAction::Open(url, by), reply) => {
                    if self.tabs.len() < 4096 {
                        let mut to = Navigation::to(url);
                        to.initiator = Some(by);
                        self.open_navigation(to, false, now);
                        self.service_focus = true;
                        if let Some(load) = self
                            .tabs
                            .get_mut(self.active)
                            .and_then(|t| t.loading.as_mut())
                        {
                            load.service = reply;
                        }
                    }
                }
            }
        }
    }
}

impl Browser {
    /// Selection of the active editor or page. The number identifies the owner.
    pub fn service_selection(&self) -> Option<(u64, ServiceText)> {
        if !self.in_front || self.asked().is_some() || self.is_covered() || self.dev_has_keys() {
            return None;
        }
        let edit = if self.finds() {
            Some((&self.find.as_ref()?.edit, 1))
        } else if self.focused {
            Some((&self.edit, 0))
        } else {
            None
        };
        if let Some((edit, kind)) = edit {
            let part = edit.selection();
            if part.is_empty() || part.len() > SERVICE_LIMIT || self.composing.is_some() {
                return None;
            }
            return Some((
                u64::MAX - kind,
                ServiceText {
                    text: edit.selected().into(),
                    field: Some(0),
                    ends: [0, part.start as u32, 0, part.end as u32],
                },
            ));
        }
        if self.vault().is_some() || !self.panes.is_plain() {
            return None;
        }
        let s = self.shown()?;
        Some((s.page.id, s.live.overlay.service.clone()?))
    }

    /// Apply a Service result once, preserving the normal editor event path.
    pub fn service_replace(&mut self, old: (u64, ServiceText), text: String, now: Instant) {
        if text.len() > SERVICE_LIMIT || old.1.field.is_none() || self.service_selection().as_ref() != Some(&old) {
            return;
        }
        if self.finds() {
            if let Some(f) = &mut self.find {
                f.edit.insert(&text);
            }
            self.toolbar_dirty = true;
            self.look_for();
        } else if self.focused {
            self.edit.insert(&text);
            self.toolbar_dirty = true;
            self.suggest();
        } else {
            self.act(now);
            if let Some(s) = self.shown_mut() {
                s.page.send(Command::Service(old.1, text));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_queue_opens_focuses_navigates_and_delivers_one_click() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let start = Instant::now();
        let server = std::thread::spawn(move || {
            while start.elapsed() < Duration::from_secs(15) {
                let Ok((mut stream, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(2));
                    continue;
                };
                // On macOS the stream inherits the listener's nonblocking mode.
                // A connection can arrive before the first byte of the request.
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(1)))
                    .unwrap();
                let mut request = [0; 4096];
                let n = stream.read(&mut request).unwrap_or_default();
                if n == 0 {
                    continue;
                }
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 4\r\nConnection: close\r\n\r\n<p>x");
                if request[..n].starts_with(b"GET /next ") {
                    break;
                }
            }
        });
        let options = crate::Options {
            notifier: Some(crate::Notifier(Arc::new(|_, _, _| {}))),
            local_only: true,
            ..Default::default()
        };
        let mut b = Browser::new(options, (600, 400), 1., Arc::new(|| {}));
        let windows = b.house.services.clone();
        let request = |b: &mut Browser, action| {
            let (send, receive) = std::sync::mpsc::channel();
            let step = match &action {
                WindowAction::Open(..) => "open",
                WindowAction::Focus(..) => "focus",
                WindowAction::Navigate(..) => "navigate",
            };
            windows.request(action, Box::new(move |id| send.send(id).unwrap()));
            loop {
                b.update(Instant::now());
                if let Ok(id) = receive.try_recv() {
                    let id = id.unwrap_or_else(|| panic!("{step}: no client at {}", b.url()));
                    assert_eq!(b.shown().unwrap().page.service_client(), Some(id.as_str()), "{step}");
                    break id;
                }
                assert!(start.elapsed() < Duration::from_secs(15));
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let script = lean_shell::parse_input_url(&format!("{origin}/sw.js")).unwrap();
        let by = lean_shell::security::PageSecurity::new(
            &script,
            &[],
            Some(lean_net::AddressSpace::Loopback),
        )
        .as_initiator();
        let check_source = |b: &Browser| {
            let entry = b.tab().unwrap().history.current().unwrap();
            assert_eq!(entry.initiator.as_ref(), Some(&by));
        };
        let id = request(
            &mut b,
            WindowAction::Open(format!("{origin}/first"), by.clone()),
        );
        check_source(&b);
        assert!(b.take_service_focus());
        b.open_tab("about:newtab", false, Instant::now());
        assert_eq!(request(&mut b, WindowAction::Focus(id.clone())), id);
        assert!(b.take_service_focus());
        assert_eq!(b.url(), format!("{origin}/first"));
        let next = request(
            &mut b,
            WindowAction::Navigate(id.clone(), format!("{origin}/next"), by.clone()),
        );
        check_source(&b);
        assert_ne!(id, next);
        assert_eq!(b.url(), format!("{origin}/next"));
        server.join().unwrap();

        b.store()
            .permissions
            .set(&origin, crate::permissions::Kind::Notifications, true);
        let (send, receive) = std::sync::mpsc::channel();
        assert!(windows.show(
            &origin,
            "title",
            "",
            Box::new(move || send.send(()).unwrap())
        ));
        b.update(Instant::now());
        let (_, number, part) = b.card_deeds().remove(0);
        assert!(receive.try_recv().is_err());
        b.act_on_card(number, part, Instant::now());
        assert_eq!(receive.try_recv(), Ok(()));
        assert!(b.card_deeds().is_empty());
    }

    #[test]
    fn production_queue_rejects_stale_clients_and_unpermitted_notices() {
        let mut browser = Browser::new(
            super::super::Options {
                local_only: true,
                ..Default::default()
            },
            (400, 300),
            1.,
            Arc::new(|| {}),
        );
        let windows = browser.house.services.clone();
        assert!(!windows.show("https://a.test", "title", "", Box::new(|| panic!())));
        let (send, receive) = std::sync::mpsc::channel();
        windows.request(
            WindowAction::Focus("gone".into()),
            Box::new(move |id| send.send(id).unwrap()),
        );
        browser.tend_services(Instant::now() + Duration::from_secs(6));
        assert_eq!(receive.try_recv(), Ok(None));
        assert!(!browser.take_service_focus());
    }
}
