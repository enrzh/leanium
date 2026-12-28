//! Responses that go to a file: [`Client::download`] with progress, cancelling and resuming, and
//! [`DownloadFile`] for a response that turned out to be a download while it was being read.

use std::fs::{File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::{CacheMode, Client, IdleTimeout, NetError, Request, Response};

/// Where an interrupted download can go on. Plain data, so that it can be kept across a restart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResumePoint {
    /// Bytes of the file that are good.
    pub received: u64,
    /// The strong `ETag` or `Last-Modified` the bytes belong to, for `If-Range`.
    pub validator: String,
    /// Size of the whole, if known.
    pub total: Option<u64>,
}

/// What [`Client::download`] is to do.
#[derive(Debug, Clone)]
pub struct Download {
    /// The request. Its cache mode, `Range` headers and accepted encodings are replaced; its size
    /// limit counts only if set here, and an idle timeout replaces the total one.
    pub request: Request,
    /// The file to write: created, or emptied unless `resume` is given. Use
    /// [`create_unique`](crate::create_unique) to get one, preferably under a temporary name that
    /// is changed when the download is complete.
    pub path: PathBuf,
    /// Go on where [`DownloadFailed::resume`] left off. If the server has another version by now,
    /// or does not do ranges, the download starts again from the beginning.
    pub resume: Option<ResumePoint>,
}

/// How far a download is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DownloadProgress {
    /// Bytes in the file, those of an earlier attempt included.
    pub received: u64,
    /// Size of the whole, if the server said so.
    pub total: Option<u64>,
}

/// A finished download.
#[derive(Debug, Clone)]
pub struct Downloaded {
    /// Status, headers, type and final URL; no body.
    pub response: Response,
    /// Size of the file.
    pub bytes: u64,
    /// Whether bytes of an earlier attempt were kept.
    pub resumed: bool,
}

/// Why a download ended early. The file stays as it is.
#[derive(Debug, Clone)]
pub struct DownloadFailed {
    /// What went wrong; [`NetError::Cancelled`] if `progress` returned `false` or the request was
    /// cancelled, [`NetError::Io`] if the file could not be written.
    pub error: NetError,
    /// The HTTP status, if that is the reason.
    pub status: Option<u16>,
    /// Given if the download can go on from here.
    pub resume: Option<ResumePoint>,
}

impl std::fmt::Display for DownloadFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.error.fmt(f)
    }
}

impl std::error::Error for DownloadFailed {}

/// A file being filled from a response, which may already be under way (from the callbacks of
/// [`Client::fetch_streaming_sized`]).
#[derive(Debug)]
pub struct DownloadFile {
    file: File,
    received: u64,
    total: Option<u64>,
    validator: Option<String>,
}

fn io(e: std::io::Error) -> NetError {
    NetError::Io(format!("download: {e}"))
}

impl DownloadFile {
    /// Starts a file for `response`. `file` is written from its beginning; `total` is the length of
    /// the body, if known.
    pub fn new(file: File, response: &Response, total: Option<u64>) -> DownloadFile {
        // Without a length there is no telling a cut body from a compressed or a whole one.
        let ranges = total.is_some() && response.status == 200 && !response.header("accept-ranges").is_some_and(|v| v.trim().eq_ignore_ascii_case("none"));
        DownloadFile { file, received: 0, total, validator: if ranges { validator(response) } else { None } }
    }

    /// Appends a piece of the body.
    ///
    /// # Errors
    ///
    /// [`NetError::Io`] when the disk is full, for example. What was written before still counts.
    pub fn write(&mut self, data: &[u8]) -> Result<(), NetError> {
        self.file.write_all(data).map_err(io)?;
        self.received += data.len() as u64;
        Ok(())
    }

    /// How far it is.
    pub fn progress(&self) -> DownloadProgress {
        DownloadProgress { received: self.received, total: self.total }
    }

    /// Where the download could go on if it ended now.
    pub fn resume_point(&self) -> Option<ResumePoint> {
        self.checkpoint().filter(|_| self.received > 0)
    }

    /// Includes a fresh header before the first byte, for crash recovery by file length.
    pub fn checkpoint(&self) -> Option<ResumePoint> {
        let validator = self.validator.clone()?;
        Some(ResumePoint { received: self.received, validator, total: self.total })
    }

    /// Checks the size and waits until the content is on the disk.
    ///
    /// # Errors
    ///
    /// [`NetError::Protocol`] if bytes are missing, [`NetError::Io`] from the file system.
    pub fn finish(self) -> Result<u64, NetError> {
        if self.total.is_some_and(|t| t != self.received) {
            return Err(NetError::Protocol(format!("download has {} bytes, expected {}", self.received, self.total.unwrap_or(0))));
        }
        self.file.sync_all().map_err(io)?;
        Ok(self.received)
    }
}

/// A value for `If-Range`: a strong entity tag, or a date that is one (RFC 9110 section 8.8.2.2).
fn validator(r: &Response) -> Option<String> {
    if let Some(tag) = r.header("etag").map(str::trim).filter(|t| t.len() > 2 && t.starts_with('"')) {
        return Some(tag.into());
    }
    let modified = r.header("last-modified")?.trim();
    let date = crate::cache::parse_http_date(r.header("date")?)?;
    let age = date.duration_since(crate::cache::parse_http_date(modified)?).ok()?;
    (age >= Duration::from_secs(60)).then(|| modified.into())
}

/// `bytes 5-9/10` as (first, last, total).
pub(crate) fn content_range(v: &str) -> Option<(u64, u64, Option<u64>)> {
    let (range, total) = v.trim().strip_prefix("bytes ")?.split_once('/')?;
    let (first, last) = range.trim().split_once('-')?;
    let (first, last) = (first.trim().parse().ok()?, last.trim().parse().ok()?);
    let total = match total.trim() {
        "*" => None,
        t => Some(t.parse().ok()?),
    };
    // One more than the last must be a number too.
    (first <= last && last < u64::MAX && total.is_none_or(|t| last < t)).then_some((first, last, total))
}

enum Verdict {
    Bad(NetError, Option<u16>),
    /// The server cannot go on from there: once more from the beginning.
    Restart,
    /// Every byte was there already.
    Complete,
}

enum Target<'a> {
    Path(&'a Path),
    Handles {
        partial: Option<File>,
        fresh: &'a mut dyn FnMut(&Response, Option<u64>) -> Result<DownloadFile, NetError>,
    },
}

impl Client {
    /// Fetches into a file. `progress` is called when the head is there and after every piece
    /// written; `false` ends the download. Only statuses 200 and 206 are saved.
    ///
    /// The body is written as it arrives, at most one piece of 64 KiB is in memory. The file has the
    /// permissions of any new file and carries no mark of where it came from: before giving it its
    /// final name, the caller sets what its system has for that (the quarantine attribute on macOS,
    /// `Zone.Identifier` on Windows).
    ///
    /// # Errors
    ///
    /// Those of [`fetch`](Self::fetch), a status that is no success, and errors of the file.
    pub fn download(&self, d: &Download, mut progress: impl FnMut(&DownloadProgress) -> bool) -> Result<Downloaded, DownloadFailed> {
        self.transfer(&d.request, d.resume.clone(), Target::Path(&d.path), &mut progress)
    }

    /// Resumes on a verified handle. Every full response gets a fresh file so a
    /// persisted checkpoint can never refer to bytes of a different version.
    pub fn download_into(
        &self,
        request: &Request,
        partial: Option<(File, ResumePoint)>,
        mut fresh: impl FnMut(&Response, Option<u64>) -> Result<DownloadFile, NetError>,
        mut progress: impl FnMut(&DownloadProgress) -> bool,
    ) -> Result<Downloaded, DownloadFailed> {
        let (file, resume) = partial.unzip();
        self.transfer(request, resume, Target::Handles { partial: file, fresh: &mut fresh }, &mut progress)
    }

    fn transfer(
        &self,
        request: &Request,
        resume: Option<ResumePoint>,
        mut target: Target<'_>,
        progress: &mut dyn FnMut(&DownloadProgress) -> bool,
    ) -> Result<Downloaded, DownloadFailed> {
        let mut resume = resume.filter(|r| r.received > 0 && !r.validator.is_empty());
        loop {
            let keep = resume.as_ref().map(|r| r.received);
            let opened = match &mut target {
                Target::Path(path) => open(path, keep),
                Target::Handles { partial, .. } => match partial.take().zip(keep) {
                    Some((file, keep)) => prepare(file, keep),
                    None => Ok(None),
                },
            };
            let opened = opened.map_err(|error| DownloadFailed { error, status: None, resume: resume.clone() })?;
            match self.download_once(request, resume.as_ref(), opened, &mut target, progress) {
                Err((Verdict::Restart, _)) if resume.is_some() => resume = None,
                Err((Verdict::Bad(error, status), left)) => return Err(DownloadFailed { error, status, resume: left }),
                Err((Verdict::Restart | Verdict::Complete, _)) => {
                    return Err(DownloadFailed { error: NetError::Protocol("unexpected answer to a range request".into()), status: None, resume: None })
                }
                Ok(done) => return Ok(done),
            }
        }
    }

    fn download_once(
        &self,
        request: &Request,
        resume: Option<&ResumePoint>,
        file: Option<File>,
        target: &mut Target<'_>,
        progress: &mut dyn FnMut(&DownloadProgress) -> bool,
    ) -> Result<Downloaded, (Verdict, Option<ResumePoint>)> {
        let fail = |e, left: Option<&ResumePoint>| (Verdict::Bad(e, None), left.cloned());
        if resume.is_some() && file.is_none() {
            return Err((Verdict::Restart, None));
        }

        let mut req = request.clone();
        req.headers.retain(|(k, _)| !["range", "if-range", "accept-encoding"].iter().any(|n| k.eq_ignore_ascii_case(n)));
        // The bytes on disk are counted, so they have to be those of the server.
        req.headers.push(("Accept-Encoding".into(), "identity".into()));
        if let Some(r) = resume {
            req.headers.push(("Range".into(), format!("bytes={}-", r.received)));
            req.headers.push(("If-Range".into(), r.validator.clone()));
        }
        req.cache_mode = CacheMode::NoStore;
        req.max_response_bytes = req.max_response_bytes.or(Some(usize::MAX));
        if req.idle_timeout == IdleTimeout::Default {
            req.idle_timeout = IdleTimeout::After(self.read_timeout().unwrap_or(Duration::from_secs(60)));
        }

        // Both callbacks need these.
        let state = std::cell::RefCell::new((file, None::<DownloadFile>, None::<Verdict>, false));
        let progress = std::cell::RefCell::new(progress);
        let result = self.fetch_streaming_sized(
            &req,
            |head, _, length| {
                let mut s = state.borrow_mut();
                let (file, out, verdict, resumed) = &mut *s;
                let start = match &mut *target {
                    Target::Handles { fresh, .. } if head.status == 200 => fresh(head, length).map_err(|e| Verdict::Bad(e, None)),
                    _ => begin(head, length, resume, file),
                };
                match start {
                    Ok(f) => {
                        *resumed = f.received > 0;
                        let go = (progress.borrow_mut())(&f.progress());
                        *out = Some(f);
                        go
                    }
                    Err(v) => {
                        *verdict = Some(v);
                        false
                    }
                }
            },
            |data| {
                let mut s = state.borrow_mut();
                let (_, out, verdict, _) = &mut *s;
                let Some(f) = out else { return false };
                if let Err(e) = f.write(data) {
                    *verdict = Some(Verdict::Bad(e, None));
                    return false;
                }
                (progress.borrow_mut())(&f.progress())
            },
        );
        let (_, out, verdict, resumed) = state.into_inner();
        let left = match &out {
            Some(f) => f.resume_point(),
            None => resume.cloned(),
        };
        match (verdict, result, out) {
            (Some(Verdict::Complete), ..) => {
                let bytes = resume.map_or(0, |r| r.received);
                let response = Response { status: 206, headers: Vec::new(), body: Vec::new(), final_url: request.url.clone(), mime: String::new(), charset: None };
                Ok(Downloaded { response, bytes, resumed: true })
            }
            (Some(v), ..) => Err((v, left)),
            (None, Err(e), _) => Err(fail(e, left.as_ref())),
            (None, Ok(f), Some(file)) => {
                let bytes = file.finish().map_err(|e| fail(e, left.as_ref()))?;
                Ok(Downloaded { response: f.response, bytes, resumed })
            }
            (None, Ok(_), None) => Err(fail(NetError::Protocol("no response head".into()), None)),
        }
    }
}

/// Decides from the head how the file goes on.
fn begin(head: &Response, length: Option<u64>, resume: Option<&ResumePoint>, file: &mut Option<File>) -> Result<DownloadFile, Verdict> {
    let bad = |m: &str| Verdict::Bad(NetError::Protocol(m.into()), None);
    let mut take = || file.take().ok_or_else(|| bad("missing download file"));
    match (head.status, resume) {
        (200, _) => {
            let mut file = take()?;
            // Another version, or no ranges here: what is there is worth nothing.
            file.set_len(0).and_then(|()| file.seek(SeekFrom::Start(0))).map_err(|e| Verdict::Bad(io(e), None))?;
            Ok(DownloadFile::new(file, head, length))
        }
        (206, Some(r)) => {
            let (first, last, total) = head.header("content-range").and_then(content_range).ok_or(Verdict::Restart)?;
            let same = r.total.is_none() || total.is_none() || r.total == total;
            let tag = head.header("etag").is_none_or(|t| !r.validator.starts_with('"') || t.trim() == r.validator);
            // A part that ends early would need another request for the rest.
            let whole = total.is_none_or(|t| last + 1 == t) && length.is_none_or(|l| l == last - first + 1);
            if first != r.received || !same || !tag || !whole {
                return Err(Verdict::Restart);
            }
            Ok(DownloadFile { file: take()?, received: r.received, total: Some(last + 1), validator: Some(r.validator.clone()) })
        }
        (416, Some(r)) => {
            let total = head.header("content-range").and_then(|v| v.trim().strip_prefix("bytes */")?.trim().parse::<u64>().ok());
            Err(if r.total == Some(r.received) && total == r.total { Verdict::Complete } else { Verdict::Restart })
        }
        (s, _) => Err(Verdict::Bad(NetError::Protocol(format!("HTTP status {s}")), Some(s))),
    }
}

/// Opens the file: emptied, or cut to `keep` bytes with the position at its end. `None` if it does
/// not have that many.
fn open(path: &Path, keep: Option<u64>) -> Result<Option<File>, NetError> {
    let Some(keep) = keep else {
        return OpenOptions::new().write(true).create(true).truncate(true).open(path).map(Some).map_err(io);
    };
    let file = match OpenOptions::new().write(true).open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io(e)),
    };
    prepare(file, keep)
}

fn prepare(mut file: File, keep: u64) -> Result<Option<File>, NetError> {
    if file.metadata().map_err(io)?.len() < keep {
        return Ok(None);
    }
    file.set_len(keep).map_err(io)?;
    file.seek(SeekFrom::Start(keep)).map_err(io)?;
    Ok(Some(file))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_and_validators() {
        assert_eq!(content_range("bytes 5-9/10"), Some((5, 9, Some(10))));
        assert_eq!(content_range("bytes 5-9/*"), Some((5, 9, None)));
        for bad in ["bytes 0-18446744073709551615/*", "bytes 9-5/10", "bytes 5-10/10", "bytes */10", "items 1-2/3", "", "bytes 1-/3"] {
            assert_eq!(content_range(bad), None, "{bad}");
        }
        let r = |h: &[(&str, &str)]| Response {
            status: 200,
            headers: h.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            body: vec![],
            final_url: String::new(),
            mime: String::new(),
            charset: None,
        };
        let (old, now, soon) = ("Sun, 06 Nov 1994 08:49:37 GMT", "Sun, 06 Nov 1994 09:49:37 GMT", "Sun, 06 Nov 1994 08:49:40 GMT");
        assert_eq!(validator(&r(&[("etag", "\"a\""), ("last-modified", old)])).as_deref(), Some("\"a\""));
        assert_eq!(validator(&r(&[("etag", "W/\"a\"")])), None);
        assert_eq!(validator(&r(&[("etag", "W/\"a\""), ("last-modified", old), ("date", now)])).as_deref(), Some(old));
        assert_eq!(validator(&r(&[("last-modified", old), ("date", soon)])), None);
        assert_eq!(validator(&r(&[("last-modified", old)])), None);
    }
}
