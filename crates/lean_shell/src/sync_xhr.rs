//! Document XHR cannot wait for the page's event loop. Workers already
//! have a different thread from the one that services their requests.
use super::*;
use lean_js::{FetchOptions, FetchRequest};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;

pub(crate) struct Loader {
    pub(super) client: Arc<Client>,
    pub(super) budget: Arc<Budget>,
    pub(super) page_url: Rc<Url>,
    pub(super) opts: Rc<LoadOptions>,
}

// A timed-out job may still be in the resolver or the broker. Keep its
// place until it really exits, even when its page has since gone away.
static ACTIVE: AtomicUsize = AtomicUsize::new(0);
struct Slot;
impl Drop for Slot {
    fn drop(&mut self) {
        ACTIVE.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Loader {
    pub(crate) fn send(
        &self,
        page: &Arc<PageSecurity>,
        mut request: FetchRequest,
        options: FetchOptions,
        timeout: Duration,
    ) -> Result<FetchResponse, &'static str> {
        let url = Url::parse(&request.url)
            .ok()
            .filter(|url| allowed(&self.page_url, url))
            .ok_or("NetworkError")?;
        ACTIVE
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                (n < 8).then(|| n + 1)
            })
            .map_err(|_| "NetworkError")?;
        let slot = Slot;
        let (client, budget, page) = (self.client.clone(), self.budget.clone(), page.clone());
        let (tx, rx) = mpsc::sync_channel(1);
        let limit = self.opts.scripts.max_script_bytes;
        let wait = timeout.min(self.opts.request_timeout);
        crate::threads::start("synchronous XHR", move || {
            let _slot = slot;
            let id = request.id;
            let result = page.note_options(&mut request, options).and_then(|()| {
                let mut wanted = SubresourceRequest::new(url, Destination::Connect);
                wanted.method = request.method;
                wanted.headers = request.headers;
                wanted.body = request.body.map(String::into_bytes).unwrap_or_default();
                let job = Job {
                    request: wanted,
                    timeout: wait,
                    max_bytes: limit,
                };
                let result = crate::pool::fetch_one(&client, &page, &job, &budget);
                let _ = page.take_info(id);
                result
            });
            let _ = tx.send(result);
        })
        .map_err(|_| "NetworkError")?;
        let answer = rx
            .recv_timeout(wait)
            .map_err(|_| "NetworkError")?
            .map_err(|_| "NetworkError")?;
        let r = answer.filtered();
        if r.status == 0 {
            return Err("NetworkError");
        }
        Ok(FetchResponse {
            status: r.status,
            url: r.final_url,
            headers: r.headers,
            body: r.body,
        })
    }
}
