//! What was fetched lately, for the developer tools of the browser. Nothing is kept unless
//! somebody watches.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use crate::client::{CacheOutcome, Client, Fetched, NetProtocol, Request};
use crate::error::NetError;
use crate::timing::ResourceTiming;

/// Most fetches that are kept, and most bytes of a header of one.
const MOST: usize = 200;
const MAX_HEADER: usize = 500;
const MAX_HEADERS: usize = 60;

/// A fetch that has ended.
#[derive(Clone, Debug)]
pub struct Watched {
    /// The method.
    pub method: String,
    /// The address that was asked for.
    pub url: String,
    /// The status, or why there is none.
    pub status: Result<u16, String>,
    /// The type.
    pub mime: String,
    /// Headers that the page or the browser has given. Those that the client adds itself, such as
    /// cookies, are not among them.
    pub asked: Vec<(String, String)>,
    /// The headers of the response.
    pub answered: Vec<(String, String)>,
    /// When what happened; `None` if it has failed.
    pub timing: Option<ResourceTiming>,
    /// It came out of the cache.
    pub cached: bool,
    /// How it came.
    pub protocol: NetProtocol,
}

#[derive(Default)]
pub(crate) struct Watching {
    // Odd while recording. A new session never accepts an old note.
    generation: AtomicU64,
    session: Mutex<Session>,
}

#[derive(Default)]
struct Session {
    panels: usize,
    list: VecDeque<Arc<Watched>>,
}

fn short(headers: &[(String, String)]) -> Vec<(String, String)> {
    let cut = |t: &str| t.chars().take(MAX_HEADER).collect::<String>();
    headers.iter().take(MAX_HEADERS).map(|(n, v)| (cut(n), cut(v))).collect()
}

impl Watching {
    pub(crate) fn note(&self, req: &Request, result: &Result<Fetched, NetError>) {
        let generation = self.generation.load(Ordering::Acquire);
        if generation % 2 == 0 {
            return;
        }
        let fetched = result.as_ref().ok();
        let response = fetched.map(|f| &f.response);
        let watched = Watched {
            method: req.method.chars().take(20).collect(),
            url: req.url.chars().take(2000).collect(),
            status: result.as_ref().map(|f| f.response.status).map_err(ToString::to_string),
            mime: response.map(|r| r.mime.clone()).unwrap_or_default(),
            asked: short(&req.headers),
            answered: response.map(|r| short(&r.headers)).unwrap_or_default(),
            timing: fetched.map(|f| f.timing.clone()),
            cached: fetched.is_some_and(|f| f.cache == CacheOutcome::Hit),
            protocol: fetched.map_or(NetProtocol::None, |f| f.protocol),
        };
        self.record(generation, watched);
    }

    fn record(&self, generation: u64, watched: Watched) {
        let mut session = self.session.lock().unwrap_or_else(PoisonError::into_inner);
        if self.generation.load(Ordering::Acquire) != generation {
            return;
        }
        let list = &mut session.list;
        if list.len() >= MOST {
            list.pop_front();
        }
        list.push_back(Arc::new(watched));
    }
}

impl Client {
    /// Opens or closes one panel. The last close forgets all recorded fetches.
    pub fn watch(&self, on: bool) {
        let mut session = self.watching.session.lock().unwrap_or_else(PoisonError::into_inner);
        let was = session.panels;
        session.panels = if on { was.saturating_add(1) } else { was.saturating_sub(1) };
        if (was == 0) != (session.panels == 0) {
            self.watching.generation.fetch_add(1, Ordering::Release);
            session.list.clear();
        }
    }

    /// The last fetches that have ended while somebody watched, the newest one last.
    pub fn watched(&self) -> Vec<Arc<Watched>> {
        self.watching.session.lock().unwrap_or_else(PoisonError::into_inner).list.iter().cloned().collect()
    }
}

#[test]
fn panels_share_a_session_but_late_notes_do_not() {
    let client = Client::new(Default::default());
    client.watch(true);
    let first = client.watching.generation.load(Ordering::Acquire);
    client.watch(true);
    client.watch(false);
    client.fetch(&Request::get("data:,hello")).unwrap();
    let note = client.watched().pop().unwrap();
    client.watch(false);
    client.watch(true);
    client.watching.record(first, (*note).clone());
    assert!(client.watched().is_empty());
}
