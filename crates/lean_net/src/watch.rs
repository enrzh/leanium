//! What was fetched lately, for the developer tools of the browser. Nothing is kept unless
//! somebody watches.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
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
    on: AtomicBool,
    list: Mutex<VecDeque<Arc<Watched>>>,
}

fn short(headers: &[(String, String)]) -> Vec<(String, String)> {
    let cut = |t: &str| t.chars().take(MAX_HEADER).collect::<String>();
    headers.iter().take(MAX_HEADERS).map(|(n, v)| (cut(n), cut(v))).collect()
}

impl Watching {
    pub(crate) fn note(&self, req: &Request, result: &Result<Fetched, NetError>) {
        if !self.on.load(Ordering::Acquire) {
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
        let mut list = self.list.lock().unwrap_or_else(PoisonError::into_inner);
        if list.len() >= MOST {
            list.pop_front();
        }
        list.push_back(Arc::new(watched));
    }
}

impl Client {
    /// Keeps what is fetched from now on, for [`watched`](Self::watched), or forgets all of it.
    pub fn watch(&self, on: bool) {
        self.watching.on.store(on, Ordering::Release);
        if !on {
            *self.watching.list.lock().unwrap_or_else(PoisonError::into_inner) = VecDeque::new();
        }
    }

    /// The last fetches that have ended while somebody watched, the newest one last.
    pub fn watched(&self) -> Vec<Arc<Watched>> {
        self.watching.list.lock().unwrap_or_else(PoisonError::into_inner).iter().cloned().collect()
    }
}
