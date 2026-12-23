//! A document on its way from the network: its bytes, and its text.

use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use encoding_rs::{Decoder, Encoding, UTF_16BE, UTF_16LE, UTF_8, WINDOWS_1252, X_USER_DEFINED};
use lean_dom::atoms as a;
use lean_net::{AddressSpace, CacheMode, CancelHandle, Client, Response};
use lean_style::Url;

use crate::pool::Wake;
use crate::security::{fetch_document, Ahead, Embedding, Initiator, Piece};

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
    Head(Box<Response>, Option<AddressSpace>),
    Data(Vec<u8>),
    End(Result<(), String>),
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
    pub post: Option<&'a [u8]>,
    pub timeout: Duration,
    pub max_bytes: usize,
    pub cache_mode: CacheMode,
    /// Takes what the server announces before it answers.
    pub ahead: Ahead,
}

/// The body of a document whose head is here. Dropping it ends the request.
pub(crate) struct Incoming {
    messages: mpsc::Receiver<Message>,
    /// What has arrived and was not taken yet.
    bytes: Vec<u8>,
    /// How it ended.
    end: Option<Result<(), String>>,
    wake: Wake,
    thread: Option<JoinHandle<()>>,
    cancel: CancelHandle,
}

impl Incoming {
    /// Sends for a document and waits for its head.
    pub fn open(client: &Arc<Client>, ask: Ask) -> Result<(Response, Option<AddressSpace>, Incoming), String> {
        let (tx, messages) = mpsc::channel();
        let wake = Wake::default();
        let (client, theirs) = (client.clone(), wake.clone());
        let (url, initiator, post) = (ask.url.clone(), ask.initiator.cloned(), ask.post.map(<[u8]>::to_vec));
        let limits = (ask.timeout, ask.max_bytes, ask.cache_mode);
        let (frame, cancel, ahead) = (ask.frame.cloned(), ask.cancel, ask.ahead);
        let theirs_to_end = cancel.clone();
        let thread = std::thread::spawn(move || {
            let send = |m| {
                let sent = tx.send(m).is_ok();
                theirs.wake();
                sent
            };
            let mut sink = |piece: Piece| {
                send(match piece {
                    Piece::Head(head, space) => Message::Head(Box::new(head), space),
                    Piece::Data(data) => Message::Data(data.to_vec()),
                })
            };
            let end = fetch_document(&client, &url, initiator.as_ref(), frame.as_ref(), post.as_deref(), limits, &theirs_to_end, &ahead, &mut sink);
            send(Message::End(end));
        });
        match messages.recv() {
            Ok(Message::Head(head, space)) => Ok((*head, space, Incoming { messages, bytes: Vec::new(), end: None, wake, thread: Some(thread), cancel })),
            Ok(Message::End(Err(e))) => {
                let _ = thread.join();
                Err(e)
            }
            _ => Err("the request ended without an answer".into()),
        }
    }

    /// A document whose text is here.
    pub fn of(text: &str) -> Incoming {
        Incoming {
            messages: mpsc::channel().1,
            bytes: text.as_bytes().to_vec(),
            end: Some(Ok(())),
            wake: Wake::default(),
            thread: None,
            cancel: CancelHandle::new(),
        }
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
            Message::Head(..) => {}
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
    decoder: Option<Decoder>,
    /// Kept until the encoding is known.
    start: Vec<u8>,
    ended: bool,
}

impl Text {
    /// `hint` is the `charset` of the response.
    pub fn new(hint: Option<String>) -> Text {
        Text { hint, decoder: None, start: Vec::new(), ended: false }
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
        self.start.extend_from_slice(bytes);
        if let Some((encoding, bom)) = detect(&self.start, self.hint.as_deref(), last) {
            let start = std::mem::take(&mut self.start);
            let mut decoder = encoding.new_decoder_without_bom_handling();
            decode(&mut decoder, &start[bom..], last, out);
            self.decoder = Some(decoder);
        }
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

/// The encoding and the length of the byte order mark, as `lean_dom` chooses
/// them. `None` if more bytes could change the answer.
fn detect(bytes: &[u8], hint: Option<&str>, last: bool) -> Option<(&'static Encoding, usize)> {
    if bytes.len() < 3 && !last {
        return None;
    }
    if let Some(found) = Encoding::for_bom(bytes) {
        return Some(found);
    }
    if let Some(e) = hint.and_then(|h| Encoding::for_label(h.as_bytes())) {
        return Some((e, 0));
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
                let (mut text, mut out) = (Text::new(hint.map(str::to_owned)), String::new());
                bytes.chunks(size).for_each(|c| text.push(c, false, &mut out));
                text.push(b"", true, &mut out);
                let got = lean_dom::parse_html(out.as_bytes(), Some("utf-8"));
                assert_eq!(lean_dom::serialize(&got, got.root()), lean_dom::serialize(&want, want.root()), "{bytes:?} {size}");
            }
        }
    }
}
