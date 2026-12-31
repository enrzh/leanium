//! A document on its way from the network: its bytes, and its text.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use encoding_rs::{Decoder, Encoding, UTF_16BE, UTF_16LE, UTF_8, WINDOWS_1252, X_USER_DEFINED};
use lean_dom::{atoms as a, DocumentType};
use lean_net::{compute_mime, is_download, AddressSpace, CacheMode, CancelHandle, Client, Request, Response, SNIFF_LENGTH};
use lean_style::Url;

use crate::{paper_page, picture_page};
use crate::pool::Wake;
use crate::session::FormBody;
use crate::security::{fetch_document, Ahead, Embedding, Initiator, Piece};
use crate::threads;

mod supply;

pub use supply::{supply, Supplied, Supply};

/// The encoding may be declared in this many bytes.
const PRESCAN: usize = 1024;
/// A document that looks like it was made to grow is looked at for this long,
/// or for this many bytes, before it is taken.
const LOOK_BYTES: usize = 512 << 10;
const LOOK_GAP: Duration = Duration::from_millis(250);
/// The same for the first few bytes, which may be the head of a page whose rest
/// takes longer.
const FIRST_BYTES: usize = 16 << 10;
const FIRST_GAP: Duration = Duration::from_millis(20);

enum Message {
    Head(Box<Head>),
    Data(Vec<u8>),
    End(Result<(), String>),
}

/// The bytes that decide whether an answer is a page are waited for this long.
const LOOK: Duration = Duration::from_secs(1);
/// Bytes of a file that wait for the disk.
const AHEAD: usize = 1 << 20;

/// The answer to a request for a document, without its body.
pub(crate) struct Head {
    pub response: Response,
    pub space: Option<AddressSpace>,
    /// The size of the body, if the server has told it.
    pub total: Option<u64>,
    /// What was asked for last, after redirects.
    pub request: Request,
    /// It is not to be shown, but saved.
    pub is_file: bool,
}

/// Keeps the network from running away from the disk, or from the process that shows
/// the page. A page that is shown here has its limit instead.
#[derive(Default)]
struct Flow {
    is_file: AtomicBool,
    /// It is a PDF file: large, but not without end, so it may take its time.
    is_paper: AtomicBool,
    /// It goes on to another process, which may be slow.
    is_handed: AtomicBool,
    waiting: Mutex<usize>,
    room: Condvar,
}

impl Flow {
    fn waiting(&self) -> MutexGuard<'_, usize> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Bytes have been sent on. Waits until there is room for more, and says how long that took:
    /// it is not the fault of the server.
    fn sent(&self, bytes: usize, cancel: &CancelHandle) -> Duration {
        let start = Instant::now();
        let mut waiting = self.waiting();
        *waiting += bytes;
        let is_bounded = || self.is_file.load(Ordering::Acquire) || self.is_handed.load(Ordering::Acquire);
        while is_bounded() && *waiting > AHEAD && !cancel.is_cancelled() {
            waiting = self.room.wait_timeout(waiting, Duration::from_millis(100)).unwrap_or_else(PoisonError::into_inner).0;
        }
        start.elapsed()
    }

    fn taken(&self, bytes: usize) {
        let mut waiting = self.waiting();
        *waiting = waiting.saturating_sub(bytes);
        self.room.notify_one();
    }
}

/// How a document is read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Kind {
    #[default]
    Html,
    /// HTML from the attribute of a frame.
    Srcdoc,
    /// XHTML, SVG and other XML.
    Xml,
    /// Text without markup.
    Text,
    /// A picture, only in frames and if script has made it, see [`picture_page`](crate::picture_page).
    Image,
    /// A PDF file, only in tabs, see [`paper_page`](crate::paper_page).
    Paper,
}

/// The type of a file that begins like HTML, but whose name says XML.
fn xml_by_name(url: &str) -> Option<&'static str> {
    let path = url.strip_prefix("file:")?.split(['?', '#']).next()?;
    match path.rsplit('/').next()?.rsplit_once('.')?.1.to_ascii_lowercase().as_str() {
        "xhtml" | "xht" => Some("application/xhtml+xml"),
        "xml" => Some("application/xml"),
        _ => None,
    }
}

impl Kind {
    /// The kind for a MIME type. What is neither is read as HTML.
    pub fn of(mime: &str) -> Kind {
        match DocumentType::from_mime(mime) {
            Some(DocumentType::Html) => Kind::Html,
            Some(_) => Kind::Xml,
            None if is_text(mime) => Kind::Text,
            None => Kind::Html,
        }
    }

    /// Whether there is a way to show it.
    fn shows(mime: &str) -> bool {
        DocumentType::from_mime(mime).is_some() || is_text(mime)
    }
}

/// Whether a type is shown as the text that it is.
fn is_text(mime: &str) -> bool {
    let mime = mime.trim().to_ascii_lowercase();
    mime.starts_with("text/") || mime.ends_with("+json") || matches!(&*mime, "application/json" | "application/javascript" | "application/x-javascript")
}

/// What is asked for.
pub(crate) struct Ask<'a> {
    pub url: &'a Url,
    pub initiator: Option<&'a Initiator>,
    /// The frame that shows it, if it is not a page of its own.
    pub frame: Option<&'a Embedding>,
    /// Ends the request from outside.
    pub cancel: CancelHandle,
    /// The body of a form.
    pub post: Option<&'a FormBody>,
    pub timeout: Duration,
    pub max_bytes: usize,
    pub cache_mode: CacheMode,
    /// It is to be saved, whatever it is.
    pub saves: bool,
    /// Transient activation at the start of this navigation.
    pub activated: bool,
    /// Takes what the server announces before it answers.
    pub ahead: Ahead,
    /// Service workers may answer.
    pub served: bool,
    /// The number that the browser knows the page by that it is to be, or zero.
    pub page: u64,
}

/// The body of a document whose head is here. Dropping it ends the request.
pub(crate) struct Incoming {
    pub kind: Kind,
    messages: mpsc::Receiver<Message>,
    /// What has arrived and was not taken yet.
    bytes: Vec<u8>,
    /// How it ended.
    end: Option<Result<(), String>>,
    wake: Wake,
    thread: Option<JoinHandle<()>>,
    cancel: CancelHandle,
    flow: Arc<Flow>,
}

impl Incoming {
    /// Sends for a document and waits for its head, and for as much of its body
    /// as it takes to tell whether it is one.
    pub fn open(client: &Arc<Client>, ask: Ask) -> Result<(Head, Incoming), String> {
        let (tx, messages) = mpsc::channel();
        let wake = Wake::default();
        let (client, theirs) = (client.clone(), wake.clone());
        let (url, initiator, post) = (ask.url.clone(), ask.initiator.cloned(), ask.post.cloned());
        let limits = (ask.timeout, ask.cache_mode);
        let (frame, cancel, ahead) = (ask.frame.cloned(), ask.cancel, ask.ahead);
        let framed = frame.is_some();
        let (theirs_to_end, saves, flow) = (cancel.clone(), ask.saves, Arc::<Flow>::default());
        let (served, page, activated) = (ask.served, ask.page, ask.activated);
        let (max_bytes, mut until, their_flow) = (ask.max_bytes, Instant::now() + ask.timeout, flow.clone());
        let thread = threads::start("document", move || {
            let send = |m| {
                let sent = tx.send(m).is_ok();
                theirs.wake();
                sent
            };
            let (mut size, mut refused) = (0, None);
            let mut sink = |piece: Piece| match piece {
                Piece::Head { response, space, total, request } => {
                    send(Message::Head(Box::new(Head { response, space, total, request, is_file: false })))
                }
                Piece::Data(data) => {
                    size += data.len();
                    // A file may be of any size and take as long as it likes.
                    if !their_flow.is_file.load(Ordering::Acquire) {
                        if size > max_bytes {
                            refused = Some(format!("response larger than {max_bytes} bytes"));
                        } else if Instant::now() > until && !their_flow.is_paper.load(Ordering::Acquire) {
                            refused = Some("timed out".to_owned());
                        }
                    }
                    refused.is_none() && send(Message::Data(data.to_vec())) && {
                        until += their_flow.sent(data.len(), &theirs_to_end);
                        true
                    }
                }
            };
            let mut end = fetch_document(&client, &url, initiator.as_ref(), frame.as_ref(), post.as_ref(), limits, saves, activated, &theirs_to_end, &ahead, served, page, &mut sink);
            if let Some(why) = refused {
                end = Err(why);
            }
            send(Message::End(end));
        });
        let thread = thread.map_err(|e| format!("no thread for the document: {e}"))?;
        match messages.recv() {
            Ok(Message::Head(head)) => {
                let mut incoming = Incoming { kind: Kind::Html, messages, bytes: Vec::new(), end: None, wake, thread: Some(thread), cancel, flow };
                let mut head = *head;
                incoming.judge(&mut head, saves, framed)?;
                if !head.is_file && head.total.is_some_and(|t| t > max_bytes as u64) {
                    return Err(format!("response larger than {max_bytes} bytes"));
                }
                Ok((head, incoming))
            }
            Ok(Message::End(Err(e))) => {
                let _ = thread.join();
                Err(e)
            }
            _ => Err("the request ended without an answer".into()),
        }
    }

    /// A document that is here.
    pub fn of(bytes: Vec<u8>, kind: Kind) -> Incoming {
        Incoming {
            kind,
            messages: mpsc::channel().1,
            bytes,
            end: Some(Ok(())),
            wake: Wake::default(),
            thread: None,
            cancel: CancelHandle::new(),
            flow: Arc::default(),
        }
    }

    /// The same for what script has made and has given the type `said`: that type, or
    /// what the bytes look like, and whether it is a file to be saved instead.
    pub fn look(bytes: &[u8], said: &str) -> (String, Kind, bool) {
        let head = bytes.get(..SNIFF_LENGTH).unwrap_or(bytes);
        let mime = compute_mime(Some(said).filter(|s| !s.trim().is_empty()), false, head);
        let picture = picture_page::takes(&mime);
        // Only tabs come here.
        let paper = paper_page::takes(&mime) && bytes.len() <= paper_page::MAX_BYTES;
        let kind = match () {
            _ if picture => Kind::Image,
            _ if paper => Kind::Paper,
            _ => Kind::of(&mime),
        };
        let is_file = is_download(None, &mime, |m| picture || paper || Kind::shows(m));
        (mime, kind, is_file)
    }

    /// Decides whether an answer is shown, and how.
    fn judge(&mut self, head: &mut Head, saves: bool, framed: bool) -> Result<(), String> {
        let r = &head.response;
        let from_web = r.final_url.starts_with("http");
        // Elsewhere there is no header, but a name.
        if let Some(mime) = xml_by_name(&r.final_url) {
            head.response.mime = mime.to_owned();
        }
        let r = &head.response;
        let said = r.header("content-type").or(Some(&*r.mime).filter(|m| !from_web && !m.is_empty())).map(str::to_owned);
        let nosniff = r.header("x-content-type-options").is_some_and(|v| v.trim().eq_ignore_ascii_case("nosniff"));
        let plain = said.is_some() && (nosniff || DocumentType::from_mime(&r.mime).is_some());
        if !plain {
            let until = Instant::now() + LOOK;
            while self.end.is_none() && self.bytes.len() < SNIFF_LENGTH {
                match self.messages.recv_timeout(until.saturating_duration_since(Instant::now())) {
                    Ok(m) => self.note(m),
                    Err(_) => break,
                }
            }
        }
        let mime = compute_mime(said.as_deref(), nosniff, &self.bytes);
        let picture = framed && picture_page::takes(&mime);
        // One that is too long is saved, if that is known now.
        let paper = !framed && paper_page::takes(&mime) && head.total.is_none_or(|t| t <= paper_page::MAX_BYTES as u64);
        self.kind = match () {
            _ if picture => Kind::Image,
            _ if paper => Kind::Paper,
            _ => Kind::of(&mime),
        };
        self.flow.is_paper.store(paper, Ordering::Release);
        let good = (200..300).contains(&r.status);
        if saves || is_download(r.header("content-disposition").filter(|_| good), &mime, |m| picture || paper || Kind::shows(m)) {
            if !good {
                return Err(format!("HTTP {}", r.status));
            }
            head.is_file = true;
            self.flow.is_file.store(true, Ordering::Release);
        }
        head.response.mime = mime;
        Ok(())
    }

    /// Ends the transfer from outside.
    pub fn cancel_handle(&self) -> CancelHandle {
        self.cancel.clone()
    }

    /// Waits for the next bytes of a file. `None` at its end.
    pub fn next_piece(&mut self) -> Option<Vec<u8>> {
        while self.bytes.is_empty() && self.end.is_none() {
            match self.messages.recv() {
                Ok(m) => self.note(m),
                Err(_) => self.end = Some(Err("the request was given up".into())),
            }
        }
        let bytes = std::mem::take(&mut self.bytes);
        self.flow.taken(bytes.len());
        (!bytes.is_empty()).then_some(bytes)
    }

    /// Told when something arrives.
    pub fn wake(&self) -> &Wake {
        &self.wake
    }

    fn note(&mut self, message: Message) {
        match message {
            Message::Data(mut data) if self.bytes.is_empty() => self.bytes = std::mem::take(&mut data),
            Message::Data(data) => self.bytes.extend_from_slice(&data),
            Message::End(end) => self.end = Some(end),
            Message::Head(_) => {}
        }
    }

    /// Takes the bytes that are here.
    pub fn take(&mut self) -> Vec<u8> {
        while self.end.is_none() {
            match self.messages.try_recv() {
                Ok(m) => self.note(m),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => self.end = Some(Err("the request was given up".into())),
            }
        }
        std::mem::take(&mut self.bytes)
    }

    /// How the transfer ended; `None` while it goes on.
    pub fn end(&self) -> Option<&Result<(), String>> {
        self.end.as_ref()
    }

    /// Refuses a document that would keep the parser busy without end or use up
    /// the memory, as far as that shows in what is here. Ordinary documents
    /// are not waited for; the limits of the parser apply to what they turn out
    /// to be.
    pub fn check(&mut self, charset: Option<&str>) -> Result<(), String> {
        if matches!(self.kind, Kind::Xml | Kind::Text | Kind::Image | Kind::Paper) {
            // Its parser has no cases that take long.
            return Ok(());
        }
        let started = Instant::now();
        loop {
            let bytes = self.take();
            self.bytes = bytes;
            let more = self.end.is_none() && self.bytes.len() < LOOK_BYTES && started.elapsed() < 4 * LOOK_GAP;
            if !more || !is_dense(&self.bytes) {
                break;
            }
            let gap = if (1..FIRST_BYTES).contains(&self.bytes.len()) { FIRST_GAP } else { LOOK_GAP };
            match self.messages.recv_timeout(gap) {
                Ok(m) => self.note(m),
                Err(_) => break,
            }
        }
        check_markup(&self.bytes, charset)
    }
}

/// As for the threads of a [`Fetcher`](crate::pool::Fetcher).
impl Drop for Incoming {
    fn drop(&mut self) {
        if self.end.is_some() {
            let _ = self.thread.take().map(JoinHandle::join);
        } else {
            self.cancel.cancel();
        }
    }
}

/// Whether the bytes consist of little but tags. Real pages do not, or are
/// small.
fn is_dense(bytes: &[u8]) -> bool {
    let tags = bytes.iter().filter(|b| **b == b'<').count();
    bytes.is_empty() || tags * 14 > bytes.len()
}

/// The limits are those for the markup of scripts.
fn check_markup(body: &[u8], charset: Option<&str>) -> Result<(), String> {
    use encoding_rs::ISO_2022_JP;
    // As `lean_dom` chooses it. In nearly all other encodings markup looks like
    // ASCII; UTF-16 cannot be declared in the document itself.
    let label = || charset.and_then(|l| Encoding::for_label(l.as_bytes()));
    let encoding = Encoding::for_bom(body).map(|found| found.0).or_else(label);
    let text = match encoding.filter(|e| *e == UTF_16LE || *e == UTF_16BE) {
        Some(utf16) => utf16.decode(body).0,
        None => String::from_utf8_lossy(body),
    };
    let most = lean_js::JsLimits::default().nodes_per_task;
    let fits = |text: &str| lean_js::estimate_markup(text, most).is_some();
    // The one where ASCII can be something else. It may be declared anywhere, so
    // the document has to pass both ways.
    if fits(&text) && (!body.contains(&0x1b) || fits(&ISO_2022_JP.decode_without_bom_handling(body).0)) {
        return Ok(());
    }
    Err("the document is too large or too deeply nested to be shown".into())
}

/// Turns the bytes of a document into text, in pieces.
pub(crate) struct Text {
    hint: Option<String>,
    kind: Kind,
    decoder: Option<Decoder>,
    /// Kept until the encoding is known.
    start: Vec<u8>,
    ended: bool,
}

impl Text {
    /// `hint` is the `charset` of the response.
    pub fn new(hint: Option<String>, kind: Kind) -> Text {
        Text { hint, kind, decoder: None, start: Vec::new(), ended: false }
    }

    /// The encoding of the document, once it is known.
    pub fn encoding(&self) -> Option<&'static Encoding> {
        self.decoder.as_ref().map(Decoder::encoding)
    }

    /// Decodes the next bytes to the end of `out`.
    pub fn push(&mut self, bytes: &[u8], last: bool, out: &mut String) {
        if self.ended {
            return;
        }
        self.ended = last;
        if let Some(decoder) = &mut self.decoder {
            return decode(decoder, bytes, last, out);
        }
        // The first delivery can already contain the entire document. Only
        // buffer it when detection needs bytes from another delivery.
        let start = if self.start.is_empty() {
            bytes
        } else {
            self.start.extend_from_slice(bytes);
            self.start.as_slice()
        };
        let Some((encoding, bom)) = detect(start, self.hint.as_deref(), self.kind, last) else {
            if self.start.is_empty() {
                self.start.extend_from_slice(bytes);
            }
            return;
        };
        if self.kind == Kind::Text {
            // To the end nothing is markup after that.
            out.push_str("<!doctype html><body><plaintext>");
        }
        let mut decoder = encoding.new_decoder_without_bom_handling();
        decode(&mut decoder, &start[bom..], last, out);
        self.start = Vec::new();
        self.decoder = Some(decoder);
    }
}

fn decode(decoder: &mut Decoder, mut bytes: &[u8], last: bool, out: &mut String) {
    loop {
        out.reserve(decoder.max_utf8_buffer_length_without_replacement(bytes.len()).unwrap_or(bytes.len()).max(16));
        let (result, read, _) = decoder.decode_to_string(bytes, out, last);
        bytes = &bytes[read..];
        if result == encoding_rs::CoderResult::InputEmpty {
            return;
        }
    }
}

/// The encoding that an XML declaration names; `None` if there may be one that
/// is not complete.
fn declared(bytes: &[u8]) -> Option<Option<&'static Encoding>> {
    const START: &[u8] = b"<?xml";
    if bytes.len() < START.len() {
        return None;
    }
    if !bytes.starts_with(START) {
        return Some(match bytes {
            [b'<', 0, b'?', 0, ..] => Some(UTF_16LE),
            [0, b'<', 0, b'?', ..] => Some(UTF_16BE),
            _ => None,
        });
    }
    let head = &bytes[..bytes.len().min(PRESCAN)];
    let Some(end) = head.iter().position(|b| *b == b'>') else {
        return (head.len() == PRESCAN).then_some(None);
    };
    let head = String::from_utf8_lossy(&head[..end]);
    let label = head.split_once("encoding").and_then(|(_, rest)| {
        let rest = rest.trim_start().strip_prefix('=')?.trim_start();
        let quote = rest.chars().next().filter(|q| matches!(q, '"' | '\''))?;
        rest[1..].split(quote).next()
    });
    // It has been read as ASCII, so it cannot be UTF-16.
    let named = label.and_then(|l| Encoding::for_label(l.as_bytes()));
    Some(named.map(|e| if e == UTF_16LE || e == UTF_16BE { UTF_8 } else { e }))
}

/// The encoding and the length of the byte order mark, as `lean_dom` chooses
/// them. `None` if more bytes could change the answer.
fn detect(bytes: &[u8], hint: Option<&str>, kind: Kind, last: bool) -> Option<(&'static Encoding, usize)> {
    if bytes.len() < 3 && !last {
        return None;
    }
    if let Some(found) = Encoding::for_bom(bytes) {
        return Some(found);
    }
    if let Some(e) = hint.and_then(|h| Encoding::for_label(h.as_bytes())) {
        return Some((e, 0));
    }
    if kind == Kind::Xml {
        return match declared(bytes) {
            None if !last => None,
            found => Some((found.flatten().unwrap_or(UTF_8), 0)),
        };
    }
    if kind == Kind::Text {
        // Nothing in it says so. Damaged UTF-8 is hardly ever anything but another
        // encoding, unless it is cut at the end.
        if bytes.len() < PRESCAN && !last {
            return None;
        }
        let ok = std::str::from_utf8(bytes).map_or_else(|e| e.error_len().is_none(), |_| true);
        return Some((if ok { UTF_8 } else { WINDOWS_1252 }, 0));
    }
    let doc = lean_dom::parse_html(&bytes[..bytes.len().min(PRESCAN)], Some("windows-1252"));
    let declared = doc.descendants(doc.root()).filter(|&n| doc.tag(n) == Some(a::META)).find_map(|n| {
        let label = |l: &str| Encoding::for_label(l.trim().as_bytes());
        doc.attr(n, a::CHARSET).and_then(label).or_else(|| {
            let kind = doc.attr(n, a::HTTP_EQUIV)?;
            let content = doc.attr(n, a::CONTENT).filter(|_| kind.trim().eq_ignore_ascii_case("content-type"))?;
            let at = content.to_ascii_lowercase().find("charset")? + "charset".len();
            let value = content[at..].trim_start().strip_prefix('=')?.trim_start();
            let value = value.trim_start_matches(['"', '\'']);
            label(value.split(['"', '\'', ';', ' ']).next()?)
        })
    });
    if declared.is_none() && bytes.len() < PRESCAN && !last {
        return None;
    }
    Some(match declared {
        Some(e) if e == UTF_16LE || e == UTF_16BE => (UTF_8, 0),
        Some(e) if e == X_USER_DEFINED => (WINDOWS_1252, 0),
        found => (found.unwrap_or(UTF_8), 0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn documents_the_parser_cannot_take() {
        let open: String = (0..5000).map(|i| format!("<b id={i}>")).collect();
        let bomb = format!("<!doctype html><p>{open}</p>{}", "<p>x</p>".repeat(20_000));
        let wide: Vec<u8> = bomb.encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert!(check_markup(bomb.as_bytes(), None).is_err());
        assert!(check_markup(bomb.as_bytes(), Some("windows-1252")).is_err());
        assert!(check_markup(&wide, Some("utf-16")).is_err());
        assert!(check_markup(&[&[0xff, 0xfe], &wide[..]].concat(), Some("utf-8")).is_err());
        assert!(check_markup("<div>".repeat(200_000).as_bytes(), None).is_err());
        assert!(check_markup("<p>x".repeat(1_100_000).as_bytes(), None).is_err());
        // In ISO-2022-JP the first tag is no tag, and hides nothing.
        let hidden = format!("\x1b$B<i c='\x1b(B{bomb}'>");
        assert!(check_markup(hidden.as_bytes(), Some("iso-2022-jp")).is_err());
        assert!(check_markup(hidden.as_bytes(), None).is_err());
        let large = "<li><a href=/x title='a > b'>one</a> two\n".repeat(100_000);
        assert!(check_markup(large.as_bytes(), None).is_ok());
        assert!(check_markup(b"", Some("nonsense")).is_ok());
        // The start of the bomb is reason enough to wait for the rest.
        assert!((1..2000).all(|n| n < 100 || is_dense(&bomb.as_bytes()[..n * 30])));
    }

    #[test]
    fn first_delivery_can_end_inside_a_character() {
        let mut text = Text::new(Some("utf-8".into()), Kind::Html);
        let mut out = String::new();
        text.push(b"<p>\xe2", false, &mut out);
        assert_eq!(out, "<p>");
        text.push(b"\x82\xac", true, &mut out);
        assert_eq!(out, "<p>€");
    }

    #[test]
    fn text_is_what_the_parser_would_read() {
        let pad = " ".repeat(1200);
        let cases: [(Vec<u8>, Option<&str>); 9] = [
            (b"<p>\xc3\xa4".to_vec(), None),
            (b"<p>\xe4".to_vec(), Some("latin1")),
            (b"<meta charset=iso-8859-1><p>\xe4".to_vec(), None),
            (b"<META http-equiv=Content-Type content='text/html; charset = \"windows-1251\"'><p>\xe4".to_vec(), None),
            (b"<!-- <meta charset=latin1> --><meta charset=utf-16><p>\xc3\xa4".to_vec(), None),
            (format!("{pad}<meta charset=latin1><p>ä").into_bytes(), None),
            (b"\xef\xbb\xbf<p>\xc3\xa4".to_vec(), Some("latin1")),
            (b"\xff\xfe<\0p\0>\0\xe4\0".to_vec(), None),
            (b"<p>\xe4\xb8".to_vec(), None),
        ];
        for (bytes, hint) in cases {
            let want = lean_dom::parse_html(&bytes, hint);
            for size in [1, 2, 7, 1 << 20] {
                let (mut text, mut out) = (Text::new(hint.map(str::to_owned), Kind::Html), String::new());
                bytes.chunks(size).for_each(|c| text.push(c, false, &mut out));
                text.push(b"", true, &mut out);
                let got = lean_dom::parse_html(out.as_bytes(), Some("utf-8"));
                assert_eq!(lean_dom::serialize(&got, got.root()), lean_dom::serialize(&want, want.root()), "{bytes:?} {size}");
            }
        }
    }

    #[test]
    fn xml_says_what_it_is_written_in() {
        let wide: Vec<u8> = "<?xml version='1.0'?><p>\u{e4}</p>".encode_utf16().flat_map(u16::to_le_bytes).collect();
        let cases: [(&[u8], Option<&str>); 6] = [
            (b"<p>\xc3\xa4</p>", None),
            (b"<?xml version='1.0' encoding = \"iso-8859-1\"?><p>\xe4</p>", None),
            (b"<?xml version='1.0'?><p>\xc3\xa4</p>", None),
            (b"<?xml version='1.0' encoding='utf-16'?><p>\xc3\xa4</p>", None),
            (b"<?xml version='1.0' encoding='utf-8'?><p>\xe4</p>", Some("latin1")),
            (&wide, None),
        ];
        for (bytes, hint) in cases {
            for size in [1, 3, 1000] {
                let (mut text, mut out) = (Text::new(hint.map(str::to_owned), Kind::Xml), String::new());
                bytes.chunks(size).for_each(|c| text.push(c, false, &mut out));
                text.push(b"", true, &mut out);
                assert!(out.ends_with("<p>\u{e4}</p>"), "{out} {size}");
            }
        }
        assert_eq!(Kind::of("application/xhtml+xml; charset=x"), Kind::Xml);
        assert_eq!(Kind::of("text/plain"), Kind::Text);
        assert_eq!(xml_by_name("file:///a.html/b.XHT?c=/d.html#e"), Some("application/xhtml+xml"));
        assert_eq!(xml_by_name("file:///a.xht/b"), None);
        assert_eq!(xml_by_name("http://a.test/b.xht"), None);
    }
}
