//! The profile worker saves one list at a time. Only the window thread touches the host.
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::time::Instant;

use super::{Browser, Extensions, Kind, Navigation};
use lean_net::Profile;

type ResultText = Result<String, String>;

enum Reply {
    Settings { window: u64, tab: u64 },
    Grant(u64),
    Remove(u64),
}

pub(super) struct Pending(Reply, Receiver<ResultText>);

impl Browser {
    fn write_list(
        &mut self,
        reply: Reply,
        edit: impl FnOnce(&Extensions, &Profile) -> ResultText + Send + 'static,
    ) {
        let list = self.shared.extensions.clone();
        let profile = self.home_profile().clone();
        let wake = self.waker.clone();
        let (send, receive) = channel();
        let work = move || {
            let _ = send.send(edit(&list, &profile));
            wake();
        };
        let pending = &self.house.extend.pending;
        if pending.borrow().len() < 32 && self.shared.extensions.enqueue(work) {
            pending.borrow_mut().push(Pending(reply, receive));
        } else {
            self.finish_write(
                reply,
                Err("The extension list is busy".into()),
                Instant::now(),
            );
        }
    }

    pub(super) fn write_settings(
        &mut self,
        index: usize,
        edit: impl FnOnce(&Extensions, &Profile) -> ResultText + Send + 'static,
    ) {
        let Some(tab) = self.tabs.get(index).map(|t| t.number.number()) else {
            return;
        };
        self.write_list(
            Reply::Settings {
                window: self.window,
                tab,
            },
            edit,
        );
    }

    pub(super) fn write_rights(&mut self, id: String, rights: Vec<String>, ask: u64, grant: bool) {
        let reply = if grant {
            Reply::Grant(ask)
        } else {
            Reply::Remove(ask)
        };
        let private = self.is_private();
        self.write_list(reply, move |list, profile| {
            if private {
                return Err("Cannot change permissions in a private window".into());
            }
            list.edit_rights(profile, &id, &rights, grant)
                .map(|()| String::new())
        });
    }

    pub(super) fn finish_writes(&mut self, now: Instant) {
        let house = self.house.clone();
        let pending = &house.extend.pending;
        if pending.borrow().is_empty() {
            return;
        }
        let waiting = std::mem::take(&mut *pending.borrow_mut());
        for Pending(reply, receive) in waiting {
            let elsewhere = matches!(&reply, Reply::Settings { window, .. } if *window != self.window && house.has(*window));
            if elsewhere {
                pending.borrow_mut().push(Pending(reply, receive));
                continue;
            }
            match receive.try_recv() {
                Ok(result) => self.finish_write(reply, result, now),
                Err(TryRecvError::Empty) => pending.borrow_mut().push(Pending(reply, receive)),
                Err(TryRecvError::Disconnected) => {
                    self.finish_write(reply, Err("Extension writer stopped".into()), now)
                }
            }
        }
    }

    fn finish_write(&mut self, reply: Reply, result: ResultText, now: Instant) {
        self.look_at_list(now);
        match reply {
            Reply::Grant(ask) => self
                .house
                .extend
                .host
                .borrow_mut()
                .answered(ask, result.is_ok()),
            Reply::Remove(ask) => self
                .house
                .extend
                .host
                .borrow_mut()
                .removed_rights(ask, result.map(drop)),
            Reply::Settings { tab, .. } => {
                self.tell(result.unwrap_or_else(|why| why));
                if let Some(index) = self.place(tab) {
                    let t = &self.tabs[index];
                    if t.loading.is_none()
                        && t.shown
                            .as_ref()
                            .is_some_and(|s| s.info.url == "about:settings")
                    {
                        self.load(index, Navigation::to("about:settings"), Kind::Replace, now);
                    }
                }
            }
        }
    }
}
