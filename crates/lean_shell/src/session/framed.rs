//! The document of a frame when the page is in a process of its own: the browser
//! fetches it, see `security::Documents`. Here is what the page process does,
//! and how the browser takes the document apart.

use super::*;
use crate::security::ask_for_frame;

impl Arrived {
    /// Waits for all of the body, up to `max` bytes, and says who has led here.
    pub(crate) fn into_framed(self, max: usize) -> Result<(Whole, String), String> {
        let referrer = self.referrer.clone();
        Ok((self.into_whole(max)?, referrer))
    }

    /// In a page process: has the browser fetch the document of a frame, if it
    /// is on the web. Else `None`.
    pub(super) fn fetch_framed(
        client: &Arc<Client>,
        to: &Navigation,
        url: &Url,
        options: &SessionOptions,
        frame: &Embedding,
    ) -> Option<Result<Reply, PageError>> {
        let answer = ask_for_frame(client, frame, url, to)?;
        let failed = |message| PageError::Fetch { url: url.to_string(), message };
        let reply = answer.and_then(|(got, bytes)| {
            let Some(shown) = got.shown else { return Ok(Reply::Nothing) };
            let at = Url::parse(&got.final_url).map_err(|e| e.to_string())?;
            let mut incoming = Incoming::of(bytes, whole::kind_of(shown.kind));
            incoming.check(got.charset.as_deref())?;
            // Where it came from is for the browser to know.
            let security = frame.document(&at, &got.headers, Some(AddressSpace::Public)).numbered(shown.document);
            Ok(Reply::Page(Box::new(Arrived {
                security,
                url: at,
                status: got.status,
                body: Some((incoming, got.charset)),
                options: options.clone(),
                client: client.clone(),
                errors: Vec::new(),
                seat: Seat::default(),
                referrer: shown.referrer,
                framed: true,
                may_seek: false,
                passages: Vec::new(),
                headers: got.headers,
            })))
        });
        Some(reply.map_err(failed))
    }
}
