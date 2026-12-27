//! A document as bytes, to hand it from the process that has fetched it to the
//! one that shows it.

use lean_ipc::still::Came;

use super::*;

/// Headers of a response that restrict the page.
const RESTRICTING: [&str; 4] = ["content-security-policy", "content-security-policy-report-only", "referrer-policy", "permissions-policy"];

/// The [kind](Whole::kind) of a PDF file.
const PAPER: u8 = 5;

/// See [`Whole::kind`].
fn number_of(kind: Kind) -> u8 {
    match kind {
        Kind::Html => 0,
        Kind::Srcdoc => 1,
        Kind::Xml => 2,
        Kind::Text => 3,
        // Only in frames, and for what script has made.
        Kind::Image => 4,
        Kind::Paper => PAPER,
    }
}

/// The other way around.
pub(super) fn kind_of(number: u8) -> Kind {
    match number {
        0 => Kind::Html,
        1 => Kind::Srcdoc,
        2 => Kind::Xml,
        4 => Kind::Image,
        PAPER => Kind::Paper,
        _ => Kind::Text,
    }
}

/// A document without its bytes, or with all of them.
#[derive(Debug)]
pub struct Whole {
    /// Its address after redirects. Of a page that script has made, that of its maker,
    /// whose origin it has.
    pub url: String,
    /// The `blob:` address of such a page.
    pub made: Option<String>,
    /// How it is parsed: a number that only this module reads.
    pub kind: u8,
    /// The encoding that the response named.
    pub charset: Option<String>,
    /// The headers that restrict the page.
    pub headers: Vec<(String, String)>,
    /// The sandboxes of its tab, if a document in one has opened that: what
    /// each allows.
    pub sandbox: Vec<String>,
    /// The bytes. None if they come after it, see [`Arrived::into_parts`].
    pub bytes: Vec<u8>,
}

impl Whole {
    /// How many bytes a document of this [`kind`](Self::kind) may have that is a page.
    pub fn most_bytes(kind: u8) -> usize {
        match kind {
            PAPER => lean_ipc::still::MAX_PAPER,
            _ => lean_ipc::still::MAX_PAGE,
        }
    }
}

/// The bytes of a document on their way from the network. Dropping it ends the request.
pub struct PageBody {
    incoming: Incoming,
    /// Bytes that it may still have.
    left: usize,
    failed: Option<String>,
}

impl PageBody {
    /// Waits for the next bytes, `None` after the last ones. For a thread that may wait.
    /// The server waits, too, if nobody asks for a while.
    pub fn next_piece(&mut self) -> Option<Vec<u8>> {
        if self.failed.is_some() {
            return None;
        }
        let piece = self.incoming.next_piece()?;
        match self.left.checked_sub(piece.len()) {
            Some(left) => {
                self.left = left;
                Some(piece)
            }
            None => {
                self.failed = Some("the document is too large for a page process".into());
                None
            }
        }
    }

    /// How it has ended, after the last bytes.
    pub fn end(&self) -> Result<(), String> {
        match &self.failed {
            Some(why) => Err(why.clone()),
            None => self.incoming.end().cloned().unwrap_or(Ok(())),
        }
    }

    /// Ends the request from another thread. Whoever waits for the next bytes hears of it.
    pub fn cancel_handle(&self) -> lean_net::CancelHandle {
        self.incoming.cancel_handle()
    }
}

impl Arrived {
    /// How many bytes it may have to be handed to another process, for
    /// [`into_whole`](Self::into_whole).
    pub fn most_bytes(&self) -> usize {
        Whole::most_bytes(self.body.as_ref().map_or(0, |(incoming, _)| number_of(incoming.kind)))
    }

    /// What the browser judges by when another process shows the document.
    pub fn judge(&self) -> crate::security::Judge {
        crate::security::Judge { security: self.security.clone(), client: self.client.clone() }
    }

    /// How the user has come here by the link `asked`, for the process that shows it.
    pub fn came(&self, asked: &str) -> Came {
        let passage = asked.split_once('#').and_then(|(_, fragment)| find::split_directive(fragment).1).filter(|_| self.may_seek);
        Came { referrer: self.referrer.clone(), status: self.status, waited: self.security.waited(), passage: passage.map(str::to_owned) }
    }

    /// In that process.
    pub fn set_came(&mut self, came: Came) {
        let now = Instant::now();
        let began = now.checked_sub(Duration::from_millis(came.waited.into())).unwrap_or(now);
        self.security.note_navigation(began, came.status);
        (self.referrer, self.status) = (came.referrer, came.status);
        if let Some(directive) = came.passage {
            (self.may_seek, self.passages) = (true, find::passages(&directive));
        }
    }

    /// Whether the page may show notifications: what the browser knows of its origin.
    pub fn set_notifications(&mut self, may: lean_js::Permission) {
        self.options.notifications = may;
    }

    /// The same, as it was said.
    pub fn notifications(&self) -> lean_js::Permission {
        self.options.notifications
    }

    /// The same, as it was said.
    pub fn world(&self) -> Option<&Arc<super::World>> {
        self.options.world.as_ref()
    }

    /// What extensions have to do with the page.
    pub fn set_world(&mut self, world: Option<Arc<super::World>>) {
        self.options.world = world;
    }

    /// Waits for all of the body, up to `max` bytes. For a thread that may
    /// wait.
    pub fn into_whole(mut self, max: usize) -> Result<Whole, String> {
        let (mut incoming, charset) = self.body.take().ok_or("there is no body")?;
        let mut bytes = Vec::new();
        while let Some(piece) = incoming.next_piece() {
            if bytes.len().saturating_add(piece.len()) > max {
                return Err("the document is too large for a page process".into());
            }
            bytes.extend_from_slice(&piece);
        }
        if let Some(Err(why)) = incoming.end() {
            return Err(why.clone());
        }
        Ok(self.head(number_of(incoming.kind), charset, bytes))
    }

    /// The same at once, with the body to be read while it arrives, up to `max` bytes.
    pub fn into_parts(mut self, max: usize) -> Result<(Whole, PageBody), String> {
        let (incoming, charset) = self.body.take().ok_or("there is no body")?;
        incoming.hand_on();
        Ok((self.head(number_of(incoming.kind), charset, Vec::new()), PageBody { incoming, left: max, failed: None }))
    }

    fn head(mut self, kind: u8, charset: Option<String>, bytes: Vec<u8>) -> Whole {
        let mut headers = std::mem::take(&mut self.headers);
        headers.retain(|(name, _)| RESTRICTING.iter().any(|r| name.eq_ignore_ascii_case(r)));
        let made = self.security.made_url().map(Url::to_string);
        // What its maker was confined by is in no header, as nobody has sent it.
        let sandbox = if made.is_some() { self.security.all_sandboxes() } else { self.security.tab().words() };
        Whole { url: self.url.to_string(), made, kind, charset, headers, sandbox, bytes }
    }

    /// A document that another process has fetched. Nothing is known of where
    /// it came from, so it counts as public and has no referrer.
    pub fn from_whole(client: &Arc<Client>, mut whole: Whole, options: SessionOptions) -> Result<Arrived, String> {
        let incoming = Incoming::of(std::mem::take(&mut whole.bytes), kind_of(whole.kind));
        Self::from_head(client, whole, incoming, options)
    }

    /// The same for one that is still arriving there.
    pub fn from_supply(client: &Arc<Client>, whole: Whole, body: Supplied, options: SessionOptions) -> Result<Arrived, String> {
        let incoming = Incoming::supplied(body, kind_of(whole.kind));
        Self::from_head(client, whole, incoming, options)
    }

    fn from_head(client: &Arc<Client>, whole: Whole, incoming: Incoming, options: SessionOptions) -> Result<Arrived, String> {
        let url = Url::parse(&whole.url).map_err(|e| e.to_string())?;
        let mut security = PageSecurity::new(&url, &whole.headers, Some(AddressSpace::Public));
        security.confine_tab(&crate::security::Confinement::from_words(&whole.sandbox));
        if let Some(made) = &whole.made {
            security = security.showing(&made::made_url(made).ok_or("not the address of a page that script has made")?);
        }
        Ok(Arrived {
            security: security.numbered(lean_ipc::frame_want::FIRST),
            url,
            status: 200,
            body: Some((incoming, whole.charset)),
            options,
            client: client.clone(),
            errors: Vec::new(),
            seat: Seat::default(),
            referrer: String::new(),
            framed: false,
            may_seek: false,
            passages: Vec::new(),
            headers: whole.headers,
            far: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arrive(sandbox: &[&str]) -> Arrived {
        let whole = Whole {
            url: "https://a.test/".into(),
            made: None,
            kind: 0,
            charset: None,
            headers: Vec::new(),
            sandbox: sandbox.iter().map(|s| (*s).to_owned()).collect(),
            bytes: b"<p>x".to_vec(),
        };
        let client = Arc::new(Client::new(lean_net::ClientConfig::default()));
        Arrived::from_whole(&client, whole, SessionOptions::default()).unwrap()
    }

    /// Neither way of showing a page takes longer ones than the other.
    #[test]
    fn a_page_may_be_as_long_as_without_a_process() {
        let here = SessionOptions::default().load.max_document_bytes;
        assert_eq!((Whole::most_bytes(number_of(Kind::Html)), Whole::most_bytes(PAPER)), (here, here));
    }

    #[test]
    fn the_bytes_come_after_the_head() {
        let (whole, mut body) = arrive(&[]).into_parts(100).unwrap();
        assert!(whole.bytes.is_empty() && whole.url == "https://a.test/");
        assert_eq!((body.next_piece(), body.next_piece(), body.end()), (Some(b"<p>x".to_vec()), None, Ok(())));
        let (_, mut body) = arrive(&[]).into_parts(3).unwrap();
        assert!(body.next_piece().is_none() && body.next_piece().is_none() && body.end().is_err());
    }

    #[test]
    fn the_sandbox_of_the_tab_comes_along() {
        let free = arrive(&[]);
        assert!(!free.security.origin().is_opaque() && !free.security.is_boxed());
        let boxed = arrive(&["allow-scripts allow-forms", "allow-scripts"]);
        // For the page, and for who judges its requests.
        for page in [&boxed.security, &boxed.judge().security] {
            assert!(page.origin().is_opaque());
            assert!(!page.is_sandboxed("allow-scripts") && page.is_sandboxed("allow-forms"));
            // And for where it leads.
            assert!(page.as_initiator().sandbox.sandboxes("allow-forms"));
        }
        let again = boxed.into_whole(100).unwrap();
        assert_eq!(again.sandbox, ["allow-scripts allow-forms", "allow-scripts"]);
        // Of a page that script has made, all count, and it has the origin of its maker.
        let whole = Whole { url: "https://a.test/".into(), made: Some("blob:https://a.test/1".into()), kind: 0, charset: None, headers: Vec::new(), sandbox: Vec::new(), bytes: Vec::new() };
        let client = Arc::new(Client::new(lean_net::ClientConfig::default()));
        let made = Arrived::from_whole(&client, whole, SessionOptions::default()).unwrap();
        assert_eq!((made.url(), made.security.origin().to_string().as_str()), ("blob:https://a.test/1", "https://a.test"));
        assert_eq!(made.into_whole(100).unwrap().made.as_deref(), Some("blob:https://a.test/1"));
        // One that allows nothing is one, too.
        assert!(arrive(&[""]).security.is_sandboxed("allow-scripts"));
    }
}
