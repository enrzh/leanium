//! The document of a frame when the page is in a process of its own: the browser
//! fetches it, see `security::Documents`. Here is what the page process does,
//! and how the browser takes the document apart.

use super::*;
use lean_ipc::frame_want::FAR;
use lean_ipc::want::Got;

use crate::security::ask_for_frame;

impl Arrived {
    /// Waits for all of the body, up to `max` bytes, and says who has led here.
    pub(crate) fn into_framed(self, max: usize) -> Result<(Whole, String), String> {
        let referrer = self.referrer.clone();
        Ok((self.into_whole(max)?, referrer))
    }

    /// The same at once, with the body to be read while it arrives.
    pub(crate) fn into_framed_parts(self, max: usize) -> Result<(Whole, PageBody, String), String> {
        let referrer = self.referrer.clone();
        let (whole, body) = self.into_parts(max)?;
        Ok((whole, body, referrer))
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
        let reply = answer.and_then(|(got, bytes)| match got.shown {
            Some(_) => Self::of_frame(client, got, bytes, options.clone(), frame).map(|a| Reply::Page(Box::new(a))),
            None => Ok(Reply::Nothing),
        });
        Some(reply.map_err(failed))
    }

    /// In a page process: the document of a frame that the browser has fetched, or
    /// word that another process has it.
    pub(crate) fn of_frame(client: &Arc<Client>, got: Got, bytes: Vec<u8>, options: SessionOptions, frame: &Embedding) -> Result<Arrived, String> {
        let kind = got.shown.as_ref().map_or(0, |shown| shown.kind);
        let mut incoming = Incoming::of(bytes, whole::kind_of(kind));
        incoming.check(got.charset.as_deref())?;
        Self::of_frame_with(client, got, incoming, options, frame)
    }

    /// The same for one that is still arriving there. The browser has looked at how it
    /// begins, as for a page.
    pub(crate) fn of_frame_supply(client: &Arc<Client>, got: Got, body: Supplied, options: SessionOptions, frame: &Embedding) -> Result<Arrived, String> {
        let kind = got.shown.as_ref().map_or(0, |shown| shown.kind);
        Self::of_frame_with(client, got, Incoming::supplied(body, whole::kind_of(kind)), options, frame)
    }

    fn of_frame_with(client: &Arc<Client>, got: Got, incoming: Incoming, options: SessionOptions, frame: &Embedding) -> Result<Arrived, String> {
        let shown = got.shown.ok_or("this is not the document of a frame")?;
        crate::blocker::expect(shown.hides);
        let far = (shown.kind == FAR).then(|| Far { frame: shown.document, origin: Some(shown.referrer.clone()).filter(|o| !o.is_empty()) });
        let at = match &far {
            // It has no address that is known here, only an origin.
            Some(far) => Url::parse(far.origin.as_deref().unwrap_or("data:,")),
            None => Url::parse(&got.final_url),
        };
        let at = at.map_err(|e| e.to_string())?;
        // Where it came from is for the browser to know.
        let security = frame.document(&at, &got.headers, Some(AddressSpace::Public));
        let security = if far.is_some() { security } else { security.numbered(shown.document) };
        // It says so when the document goes, also if that never has a script.
        crate::far::guests::guest_of(&security);
        if far.is_none() {
            security.note_navigation(Instant::now(), got.status);
        }
        Ok(Arrived {
            security,
            url: at,
            status: got.status,
            body: Some((incoming, got.charset)),
            options,
            client: client.clone(),
            errors: Vec::new(),
            seat: Seat::default(),
            referrer: if far.is_some() { String::new() } else { shown.referrer },
            framed: true,
            may_seek: false,
            passages: Vec::new(),
            headers: got.headers,
            far,
        })
    }
}
