//! Request bodies that are read while they are sent, and the `multipart/form-data` encoder.
//!
//! Nothing here holds a body in memory: HTTP/1.1 reads into its output buffer, HTTP/2 and HTTP/3
//! get pieces of [`PIECE`] bytes through a channel with room for two.

use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use bytes::Bytes;

use crate::NetError;

/// Bytes read at a time for HTTP/2 and HTTP/3.
pub(crate) const PIECE: usize = 32 * 1024;

type Reader = Box<dyn Read + Send>;

enum Source {
    Once(Mutex<Option<Reader>>),
    Open(Box<dyn Fn() -> io::Result<Reader> + Send + Sync>),
}

/// Called with the bytes read for sending so far and the total, if known.
type Progress = Arc<dyn Fn(u64, Option<u64>) + Send + Sync>;

/// A request body that is read as it is sent ([`Request::body_stream`](crate::Request::body_stream)).
/// Clones share the source.
///
/// A body that can be opened again ([`from_file`](Self::from_file), [`from_opener`](Self::from_opener),
/// [`MultipartForm`]) is sent again when a redirect (307, 308) or a safe retry needs that; one made
/// with [`from_reader`](Self::from_reader) makes such a request fail instead. A known length is sent
/// as `Content-Length` and is binding: the request fails if the source has less, and what it has
/// beyond is not sent. Without one, HTTP/1.1 uses the chunked encoding, which some servers refuse.
#[derive(Clone)]
pub struct UploadBody {
    len: Option<u64>,
    source: Arc<Source>,
    progress: Option<Progress>,
}

impl std::fmt::Debug for UploadBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UploadBody").field("len", &self.len).field("replayable", &self.is_replayable()).finish()
    }
}

impl UploadBody {
    /// The content of a file as large as it is now. It is opened when the body is sent.
    ///
    /// # Errors
    ///
    /// When `path` is not a readable regular file.
    pub fn from_file(path: impl AsRef<Path>) -> io::Result<UploadBody> {
        let path = path.as_ref().to_path_buf();
        let len = file_len(&path)?;
        Ok(UploadBody::from_opener(Some(len), move || Ok(Box::new(File::open(&path)?))))
    }

    /// What `reader` delivers, once.
    pub fn from_reader(len: Option<u64>, reader: impl Read + Send + 'static) -> UploadBody {
        UploadBody { len, source: Arc::new(Source::Once(Mutex::new(Some(Box::new(reader))))), progress: None }
    }

    /// What a new reader from `open` delivers each time the body is sent.
    pub fn from_opener(len: Option<u64>, open: impl Fn() -> io::Result<Box<dyn Read + Send>> + Send + Sync + 'static) -> UploadBody {
        UploadBody { len, source: Arc::new(Source::Open(Box::new(open))), progress: None }
    }

    /// Calls `f` as the body is read, on the thread that called `fetch`. A body that is sent again
    /// starts at 0 again.
    pub fn on_progress(mut self, f: impl Fn(u64, Option<u64>) + Send + Sync + 'static) -> UploadBody {
        self.progress = Some(Arc::new(f));
        self
    }

    /// The length, if known.
    pub fn len(&self) -> Option<u64> {
        self.len
    }

    /// Whether the length is known to be 0.
    pub fn is_empty(&self) -> bool {
        self.len == Some(0)
    }

    /// Whether the body can be sent more than once.
    pub fn is_replayable(&self) -> bool {
        matches!(*self.source, Source::Open(_))
    }

    /// Whether [`open`](Self::open) would work now.
    pub(crate) fn available(&self) -> bool {
        match &*self.source {
            Source::Open(_) => true,
            Source::Once(r) => r.lock().unwrap_or_else(|e| e.into_inner()).is_some(),
        }
    }

    pub(crate) fn open(&self) -> Result<Sending, NetError> {
        let inner = match &*self.source {
            Source::Open(f) => f().map_err(|e| NetError::Io(format!("request body: {e}")))?,
            Source::Once(r) => r.lock().unwrap_or_else(|e| e.into_inner()).take().ok_or_else(|| NetError::Protocol("the request body is needed again but can be read only once".into()))?,
        };
        Ok(Sending { inner, sent: 0, len: self.len, progress: self.progress.clone(), failed: None })
    }
}

/// A body being sent: keeps to the announced length, reports progress, stops when cancelled.
pub(crate) struct Sending {
    inner: Reader,
    sent: u64,
    len: Option<u64>,
    progress: Option<Progress>,
    /// Why reading failed; the transports turn it into errors of their own.
    pub failed: Option<String>,
}

impl Read for Sending {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if crate::ctl::cancelled() {
            return Err(io::Error::new(io::ErrorKind::ConnectionAborted, "cancelled"));
        }
        let left = self.len.map_or(u64::MAX, |l| l - self.sent);
        let room = usize::try_from(left).unwrap_or(usize::MAX).min(buf.len());
        if room == 0 {
            return Ok(0);
        }
        let r = loop {
            match self.inner.read(&mut buf[..room]) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Ok(0) if self.len.is_some() => break Err(io::Error::new(io::ErrorKind::UnexpectedEof, "it is shorter than announced")),
                r => break r,
            }
        };
        match &r {
            Ok(n) => {
                self.sent += *n as u64;
                if let (Some(p), true) = (&self.progress, *n > 0) {
                    p(self.sent, self.len);
                }
            }
            Err(e) => self.failed = Some(e.to_string()),
        }
        r
    }
}

impl Sending {
    /// The next piece for a channel; `None` at the end.
    pub(crate) fn piece(&mut self) -> Result<Option<Bytes>, NetError> {
        let mut b = vec![0; self.len.map_or(PIECE, |l| (l - self.sent).min(PIECE as u64) as usize)];
        let mut n = 0;
        while n < b.len() {
            match self.read(&mut b[n..]) {
                Ok(0) => break,
                Ok(m) => n += m,
                Err(e) => return Err(NetError::Io(format!("request body: {e}"))),
            }
        }
        b.truncate(n);
        Ok((n > 0).then(|| b.into()))
    }
}

fn file_len(path: &Path) -> io::Result<u64> {
    let m = File::open(path)?.metadata()?;
    if m.is_file() { Ok(m.len()) } else { Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file")) }
}

// ------------------------------------------------------------------ multipart/form-data

#[derive(Clone)]
enum Part {
    Bytes(Bytes),
    File(PathBuf, u64),
}

/// Builds a `multipart/form-data` body (RFC 7578, with the escaping of names that HTML
/// prescribes). Files are read while the form is sent.
///
/// ```no_run
/// use lean_net::{MultipartForm, Request};
/// # fn main() -> std::io::Result<()> {
/// let mut form = MultipartForm::new();
/// form.text("title", "Holiday");
/// form.file("photo", "beach.jpg", "image/jpeg", "/tmp/beach.jpg")?;
/// let (content_type, body) = form.finish();
/// let mut req = Request::get("https://example.com/upload");
/// req.method = "POST".into();
/// req.headers.push(("Content-Type".into(), content_type));
/// req.body_stream = Some(body);
/// # Ok(())
/// # }
/// ```
pub struct MultipartForm {
    boundary: String,
    parts: Vec<Part>,
}

impl Default for MultipartForm {
    fn default() -> Self {
        Self::new()
    }
}

impl MultipartForm {
    /// An empty form with a random boundary.
    pub fn new() -> MultipartForm {
        use chacha20poly1305::aead::rand_core::RngCore as _;
        let mut r = [0u8; 16];
        chacha20poly1305::aead::OsRng.fill_bytes(&mut r);
        let boundary = r.iter().fold(String::from("----LeaniumForm"), |s, b| s + &format!("{b:02x}"));
        MultipartForm { boundary, parts: Vec::new() }
    }

    fn head(&mut self, name: &str, file: Option<(&str, &str)>) {
        let mut h = format!("--{}\r\nContent-Disposition: form-data; name=\"{}\"", self.boundary, escape(&newlines(name)));
        if let Some((filename, mime)) = file {
            // A type that could end its line would let the page write headers of its own.
            let mime = if mime.is_empty() || mime.contains(['\r', '\n', '\0']) { "application/octet-stream" } else { mime };
            h.push_str(&format!("; filename=\"{}\"\r\nContent-Type: {mime}", escape(filename)));
        }
        h.push_str("\r\n\r\n");
        self.parts.push(Part::Bytes(h.into()));
    }

    /// Adds a text field. Line breaks become CRLF.
    pub fn text(&mut self, name: &str, value: &str) {
        self.head(name, None);
        self.parts.push(Part::Bytes((newlines(value) + "\r\n").into()));
    }

    /// Adds a file whose content is in memory. An empty `mime` means `application/octet-stream`.
    pub fn bytes(&mut self, name: &str, filename: &str, mime: &str, data: Vec<u8>) {
        self.head(name, Some((filename, mime)));
        self.parts.push(Part::Bytes(data.into()));
        self.parts.push(Part::Bytes(Bytes::from_static(b"\r\n")));
    }

    /// Adds a file from disk, as large as it is now.
    ///
    /// # Errors
    ///
    /// When `path` is not a readable regular file; the form is then unchanged.
    pub fn file(&mut self, name: &str, filename: &str, mime: &str, path: impl AsRef<Path>) -> io::Result<()> {
        let len = file_len(path.as_ref())?;
        self.head(name, Some((filename, mime)));
        self.parts.push(Part::File(path.as_ref().to_path_buf(), len));
        self.parts.push(Part::Bytes(Bytes::from_static(b"\r\n")));
        Ok(())
    }

    /// The `Content-Type` of the request and its body.
    pub fn finish(mut self) -> (String, UploadBody) {
        self.parts.push(Part::Bytes(format!("--{}--\r\n", self.boundary).into()));
        let len = self.parts.iter().map(|p| match p { Part::Bytes(b) => b.len() as u64, Part::File(_, n) => *n }).sum();
        let parts: Arc<[Part]> = self.parts.into();
        let body = UploadBody::from_opener(Some(len), move || Ok(Box::new(PartReader { parts: parts.clone(), at: 0, done: 0, file: None })));
        (format!("multipart/form-data; boundary={}", self.boundary), body)
    }
}

struct PartReader {
    parts: Arc<[Part]>,
    at: usize,
    /// Bytes of the current part already read.
    done: u64,
    file: Option<File>,
}

impl Read for PartReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while let Some(part) = self.parts.get(self.at) {
            let n = match part {
                Part::Bytes(b) => {
                    let rest = &b[self.done as usize..];
                    let n = rest.len().min(buf.len());
                    buf[..n].copy_from_slice(&rest[..n]);
                    n
                }
                Part::File(path, len) => {
                    let room = usize::try_from(len - self.done).unwrap_or(usize::MAX).min(buf.len());
                    let f = match &mut self.file {
                        Some(f) => f,
                        none => none.insert(File::open(path)?),
                    };
                    match f.read(&mut buf[..room])? {
                        // The parts after it would end up in the wrong place.
                        0 if room > 0 => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "a file became shorter")),
                        n => n,
                    }
                }
            };
            if n > 0 || buf.is_empty() {
                self.done += n as u64;
                return Ok(n);
            }
            (self.at, self.done, self.file) = (self.at + 1, 0, None);
        }
        Ok(0)
    }
}

/// CR, LF and CRLF become CRLF.
fn newlines(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n").replace('\n', "\r\n")
}

fn escape(s: &str) -> String {
    s.replace('\r', "%0D").replace('\n', "%0A").replace('"', "%22")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multipart_encoding() {
        let path = std::env::temp_dir().join(format!("lean-upload-{}", std::process::id()));
        std::fs::write(&path, b"0123456789").unwrap();
        let mut f = MultipartForm::new();
        f.text("a\"b\nc", "x\ny\r\nz");
        f.bytes("f", "q\".txt\r\nX: 1", "text/plain\r\nEvil: 1", b"\0\x01".to_vec());
        f.file("g", "g.bin", "image/png", &path).unwrap();
        assert!(f.file("h", "h", "", std::env::temp_dir()).is_err());
        let b = f.boundary.clone();
        let (ct, body) = f.finish();
        assert_eq!(ct, format!("multipart/form-data; boundary={b}"));
        let want = format!(
            "--{b}\r\nContent-Disposition: form-data; name=\"a%22b%0D%0Ac\"\r\n\r\nx\r\ny\r\nz\r\n\
             --{b}\r\nContent-Disposition: form-data; name=\"f\"; filename=\"q%22.txt%0D%0AX: 1\"\r\nContent-Type: application/octet-stream\r\n\r\n\0\x01\r\n\
             --{b}\r\nContent-Disposition: form-data; name=\"g\"; filename=\"g.bin\"\r\nContent-Type: image/png\r\n\r\n0123456789\r\n--{b}--\r\n"
        );
        for _ in 0..2 {
            let mut got = String::new();
            body.open().unwrap().read_to_string(&mut got).unwrap();
            assert_eq!(got, want);
        }
        assert_eq!(body.len(), Some(want.len() as u64));
        std::fs::write(&path, b"012").unwrap();
        assert!(body.open().unwrap().read_to_end(&mut Vec::new()).is_err(), "the file shrank");
        std::fs::remove_file(&path).unwrap();
        assert!(matches!(body.open().unwrap().piece(), Ok(Some(_)) | Err(_)));
    }

    #[test]
    fn lengths_are_binding_and_readers_are_read_once() {
        let b = UploadBody::from_reader(Some(3), &b"abcdef"[..]);
        assert!(!b.is_replayable() && b.available());
        assert_eq!(b.open().unwrap().piece().unwrap().unwrap(), "abc");
        assert!(!b.available() && b.open().is_err());
        let b = UploadBody::from_reader(Some(9), &b"abcdef"[..]);
        let mut s = b.open().unwrap();
        assert!(s.piece().is_err() && s.failed.is_some());
        let b = UploadBody::from_reader(None, io::empty());
        assert_eq!(b.open().unwrap().piece().unwrap(), None);
    }
}
