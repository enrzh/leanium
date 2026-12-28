//! Answers that are saved instead of shown.
//!
//! Whether an answer is a page is known when its head is here, and sometimes
//! the first bytes (see [`Arrived::ask`](crate::session::Arrived::ask)). Then the
//! request goes on, with the disk in place of the parser: nothing is asked for
//! twice, so it also works for the answer to a form. Only going on after an
//! interruption takes a new request.
//!
//! What has arrived is in `NAME.part`. The file gets its real name when it is
//! complete, never that of a file that is there. From its first byte on it has the
//! mark of macOS for files from the internet. Nothing is ever opened here.

use std::fmt;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use lean_net::{
    create_unique, suggested_file_name, AddressPolicy, AddressSpace, CancelHandle, Client, CookieContext, CookiePartition,
    DownloadFile, DownloadProgress, NetError, RedirectMode, Request, RequestCookies, Response, ResumePoint,
};
use lean_style::Url;

use crate::arrive::{Incoming, Kind};
use crate::security::{document_of, PageSecurity};
use crate::session::Navigation;

/// Something that a page or the user wants to be saved.
#[derive(Clone, Debug, PartialEq)]
pub enum Save {
    /// It has yet to be asked for.
    Fetch(Navigation),
    /// It has begun to arrive.
    Take(Offer),
    /// A page wanted it, but it will not come. The user is told.
    Failed {
        /// What the page would call it.
        name: String,
        /// In words of the browser.
        why: String,
    },
}

/// An answer that can be taken once.
#[derive(Clone)]
pub struct Offer(Arc<Mutex<Option<Answer>>>);

impl Offer {
    /// Ends its transfer from outside.
    pub fn cancel_handle(&self) -> CancelHandle {
        let answer = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        answer.as_ref().map_or_else(CancelHandle::new, Answer::cancel_handle)
    }

    /// Takes it.
    pub fn take(&self) -> Option<Answer> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

impl From<Answer> for Offer {
    fn from(answer: Answer) -> Offer {
        Offer(Arc::new(Mutex::new(Some(answer))))
    }
}

impl fmt::Debug for Offer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Offer")
    }
}

impl PartialEq for Offer {
    fn eq(&self, other: &Offer) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// An answer that is not shown. Dropping it ends its request.
pub struct Answer {
    name: String,
    typed: bool,
    touched: Option<Instant>,
    /// Of what script has made: the number of its document, see
    /// [`document`](Self::document).
    document: Option<u32>,
    head: Response,
    total: Option<u64>,
    /// For another try. The answer to a form has none.
    request: Option<Request>,
    incoming: Incoming,
}

impl fmt::Debug for Answer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Answer").field("name", &self.name).field("total", &self.total).finish_non_exhaustive()
    }
}

impl Answer {
    /// A picture that the server does not ask to have saved.
    pub(crate) fn is_picture(&self) -> bool {
        !lean_net::is_download(self.head.header("content-disposition"), &self.head.mime, |m| m.starts_with("image/"))
    }

    pub(crate) fn new(to: &Navigation, head: Response, total: Option<u64>, request: Request, incoming: Incoming) -> Answer {
        let named = to.download.as_deref().map(str::trim).filter(|n| !n.is_empty());
        // The server has the first word, and none but the origin of the page may
        // name files of others.
        let disposition = head.header("content-disposition");
        let mut name = suggested_file_name(disposition, &head.final_url, &head.mime);
        let has_name = disposition.is_some_and(|d| lean_net::parse_content_disposition(d).filename.is_some());
        if let Some(named) = named.filter(|_| !has_name && may_name(to, &head.final_url)) {
            name = lean_net::safe_file_name(named);
        }
        Answer {
            name,
            typed: to.initiator.is_none(),
            touched: to.touched,
            document: None,
            total,
            request: (request.method == "GET").then_some(request),
            head,
            incoming,
        }
    }

    /// Bytes that script has made, under a `blob:` URL. The name may be any.
    pub fn of(name: &str, mime: &str, bytes: Vec<u8>, touched: Option<Instant>) -> Answer {
        let total = Some(bytes.len() as u64);
        let mime = mime.split(';').next().unwrap_or("").trim().to_owned();
        let name = match name.trim() {
            "" => suggested_file_name(None, "", &mime),
            name => lean_net::safe_file_name(name),
        };
        let head = Response { status: 200, headers: Vec::new(), body: Vec::new(), final_url: String::new(), mime, charset: None };
        Answer { name, typed: false, touched, document: None, head, total, request: None, incoming: Incoming::of(bytes, Kind::Html) }
    }

    /// Notes which document has made it.
    pub(crate) fn made_in(self, page: &PageSecurity) -> Answer {
        Answer { document: document_of(page), ..self }
    }

    /// In a page process: the number by which the browser knows the document that
    /// has made it, `None` if it knows none that may speak for that.
    pub fn document(&self) -> Option<u32> {
        self.document
    }

    /// Its name, type and bytes, if they are all here already, as with
    /// [`of`](Self::of), and no more than `max`.
    pub fn into_bytes(mut self, max: usize) -> Option<(String, String, Vec<u8>)> {
        let total = self.total.filter(|_| self.request.is_none()).and_then(|t| usize::try_from(t).ok())?;
        if total > max {
            return None;
        }
        let mut bytes = Vec::new();
        while bytes.len() < total {
            let piece = self.incoming.next_piece()?;
            // It mostly comes in one.
            if bytes.is_empty() { bytes = piece } else { bytes.extend(piece) }
        }
        Some((self.name, self.head.mime, bytes))
    }

    /// Waits for all of its bytes, if they are no more than `max`.
    pub fn read(mut self, max: usize) -> Result<Vec<u8>, String> {
        let mut all = Vec::new();
        while let Some(piece) = self.incoming.next_piece() {
            if piece.len() > max.saturating_sub(all.len()) {
                return Err(format!("it is larger than {max} bytes"));
            }
            all.extend(piece);
        }
        match self.incoming.end() {
            Some(Ok(())) => Ok(all),
            Some(Err(why)) => Err(why.clone()),
            None => Err("it has not come".into()),
        }
    }

    /// Its type.
    pub fn mime(&self) -> &str {
        &self.head.mime
    }

    /// What the file is to be called.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Whether the user has typed the address.
    pub fn typed(&self) -> bool {
        self.typed
    }

    /// When the user did what has led here, if that was just before.
    pub fn touched(&self) -> Option<Instant> {
        self.touched
    }

    /// Ends the transfer from outside.
    pub fn cancel_handle(&self) -> CancelHandle {
        self.incoming.cancel_handle()
    }

    /// Gives up the transfer for one that begins later. The answer comes back if
    /// it cannot be had again.
    pub fn later(self) -> Result<Partial, Box<Answer>> {
        match self.request.clone() {
            Some(request) => Ok(Partial { name: self.name, part: None, identity: None, request: Some(request), resume: None }),
            None => Err(Box::new(self)),
        }
    }

    /// Writes it to a new file in `dir`. `progress` hears of every piece, and
    /// ends it with `false`. Blocks until it is complete.
    ///
    /// `note` hears once how it could go on if nobody could say so any more, because the program
    /// has died: from what the file has by then, see [`Kept::after_a_crash`].
    pub fn save(
        mut self,
        dir: &Path,
        mut note: impl FnMut(Kept),
        mut progress: impl FnMut(&DownloadProgress) -> bool,
    ) -> Result<PathBuf, Stopped> {
        let stop = |why: String| Stopped { why, partial: None };
        let (part, file) = new_part(dir, &self.name).map_err(stop)?;
        let mut partial = Partial { name: self.name, identity: file.metadata().ok().as_ref().and_then(identity), part: Some(part), request: self.request, resume: None };
        let mut file = DownloadFile::new(file, &self.head, self.total);
        let mut go = progress(&file.progress());
        let mut why = None;
        let mut noted = false;
        while go && why.is_none() {
            let Some(piece) = self.incoming.next_piece() else { break };
            match file.write(&piece) {
                Ok(()) => go = progress(&file.progress()),
                Err(e) => why = Some(e.to_string()),
            }
            if !std::mem::replace(&mut noted, true) {
                partial.resume = file.resume_point();
                partial.kept().into_iter().for_each(&mut note);
            }
        }
        let why = why.or_else(|| match self.incoming.end() {
            Some(Err(e)) if go => Some(e.clone()),
            Some(Ok(())) if go => None,
            _ => Some("cancelled".into()),
        });
        partial.resume = file.resume_point().filter(|_| partial.request.is_some());
        let why = why.or_else(|| file.finish().err().map(|e| e.to_string()));
        match why {
            Some(why) => Err(Stopped { why, partial: Some(partial) }),
            None => partial.finish(dir),
        }
    }
}

/// Whether the `download` attribute counts for this URL.
fn may_name(to: &Navigation, url: &str) -> bool {
    let Some(by) = &to.initiator else { return true };
    match Url::parse(url) {
        Ok(url) => url.scheme() == "data" || url.origin() == by.url.origin(),
        Err(_) => false,
    }
}

fn new_part(dir: &Path, name: &str) -> Result<(PathBuf, File), String> {
    let dir = dir.canonicalize().map_err(|e| format!("cannot write to {}: {e}", dir.display()))?;
    let (part, file) = create_unique(&dir, &format!("{name}.part")).map_err(|e| format!("cannot write to {}: {e}", dir.display()))?;
    // It may lie there for days.
    if let Err(why) = mark(&part) {
        let _ = std::fs::remove_file(&part);
        return Err(why);
    }
    Ok((part, file))
}

// Include birth time where available, since a deleted inode can be reused.
fn identity(m: &std::fs::Metadata) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let born = m.created().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_nanos());
    (m.is_file() && m.nlink() == 1).then(|| format!("{}-{}-{}", m.dev(), m.ino(), born.unwrap_or_default()))
}

fn verified(part: Option<&Path>, expected: Option<&str>) -> Option<File> {
    use std::os::unix::fs::OpenOptionsExt;
    use nix::fcntl::OFlag;
    let (part, expected) = (part?, expected?);
    // Avoid even opening a device. Check again on the handle before writing.
    if identity(&std::fs::symlink_metadata(part).ok()?)? != expected {
        return None;
    }
    let flags = (OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits();
    let file = File::options().write(true).custom_flags(flags).open(part).ok()?;
    (identity(&file.metadata().ok()?)? == expected).then_some(file)
}

/// What is written down of a download that has stopped, for the next start of the program.
#[derive(Clone, Debug, PartialEq)]
pub struct Kept {
    /// What the file is to be called.
    pub name: String,
    /// What there is of it.
    pub part: Option<PathBuf>,
    /// Identity of the original open file. Older records have none.
    pub identity: Option<String>,
    /// Where it comes from, after redirects.
    pub url: String,
    /// The page that has led there, as the server was told.
    pub referrer: Option<String>,
    /// How private the network of that page was: 0 for this machine, 1 for the local one and 2
    /// for a public one. `None` if the user has asked for it.
    pub space: Option<u8>,
    /// Which cookies go with it: 0 for none, 1 for all of the site, 2 for those that go with a
    /// link of another one.
    pub cookies: u8,
    /// Where it can go on.
    pub resume: Option<ResumePoint>,
}

impl Kept {
    /// What was noted while the file still came: all that has reached it by now is good, as it is
    /// written from its beginning to its end.
    pub fn after_a_crash(mut self) -> Kept {
        let there = verified(self.part.as_deref(), self.identity.as_deref()).and_then(|f| f.metadata().ok());
        if there.is_none() {
            self.part = None;
            self.identity = None;
        }
        self.resume = self.resume.zip(there).map(|(r, m)| ResumePoint { received: m.len(), ..r });
        self
    }
}

/// Why a download has ended before its end.
#[derive(Debug)]
pub struct Stopped {
    /// In words.
    pub why: String,
    /// What is there of it.
    pub partial: Option<Partial>,
}

/// A download that is not complete. What is there is deleted with it.
#[derive(Debug)]
pub struct Partial {
    name: String,
    part: Option<PathBuf>,
    identity: Option<String>,
    request: Option<Request>,
    resume: Option<ResumePoint>,
}

impl Drop for Partial {
    fn drop(&mut self) {
        self.discard();
    }
}

impl Partial {
    fn discard(&mut self) {
        let file = verified(self.part.as_deref(), self.identity.take().as_deref());
        if let (Some(part), Some(_file)) = (self.part.take(), file) {
            let _ = std::fs::remove_file(part);
        }
    }

    /// What to write down of it. `None` if it cannot be asked for again, or must not be written
    /// down.
    pub fn kept(&self) -> Option<Kept> {
        let request = self.request.as_ref()?;
        // A password in an address is not written down.
        Url::parse(&request.url).ok().filter(|u| matches!(u.scheme(), "http" | "https") && u.username().is_empty() && u.password().is_none())?;
        let referrer = request.headers.iter().find(|h| h.0.eq_ignore_ascii_case("referer")).map(|h| h.1.clone());
        let of_tab = request.cookie_partition == Some(CookiePartition::top_level());
        Some(Kept {
            name: self.name.clone(),
            part: self.part.clone(),
            identity: self.identity.clone(),
            url: request.url.clone(),
            referrer,
            space: match request.addresses {
                AddressPolicy::Any => None,
                AddressPolicy::AtLeast(AddressSpace::Loopback) => Some(0),
                AddressPolicy::AtLeast(AddressSpace::Local) => Some(1),
                AddressPolicy::AtLeast(AddressSpace::Public) => Some(2),
            },
            cookies: match request.cookies {
                // Those of a frame belong to the page around it, which is gone.
                RequestCookies::Send(CookieContext::SameSite) if of_tab => 1,
                RequestCookies::Send(CookieContext::CrossSiteNavigation) if of_tab => 2,
                _ => 0,
            },
            resume: self.resume.clone(),
        })
    }

    /// The same download after another start.
    pub fn again(kept: Kept) -> Partial {
        let mut request = Request::get(kept.url);
        request.redirects = RedirectMode::Manual;
        request.headers.extend(kept.referrer.map(|r| ("Referer".to_owned(), r)));
        request.addresses = match kept.space {
            None => AddressPolicy::Any,
            Some(0) => AddressPolicy::AtLeast(AddressSpace::Loopback),
            Some(1) => AddressPolicy::AtLeast(AddressSpace::Local),
            Some(_) => AddressPolicy::AtLeast(AddressSpace::Public),
        };
        request.cookies = match kept.cookies {
            1 => RequestCookies::Send(CookieContext::SameSite),
            2 => RequestCookies::Send(CookieContext::CrossSiteNavigation),
            _ => RequestCookies::Omit,
        };
        request.cookie_partition = Some(CookiePartition::top_level());
        let valid = verified(kept.part.as_deref(), kept.identity.as_deref()).is_some();
        Partial {
            name: kept.name,
            part: kept.part.filter(|_| valid),
            identity: kept.identity.filter(|_| valid),
            request: Some(request),
            resume: kept.resume.filter(|_| valid),
        }
    }

    /// Lets go of it. What is there stays, as it is written down.
    pub fn leave(mut self) {
        self.part = None;
    }

    /// Whether another try can help.
    pub fn can_go_on(&self) -> bool {
        self.request.is_some()
    }

    /// Goes on where it ended, or from the beginning if the server cannot do
    /// that or has another version by now. Like [`Answer::save`] otherwise.
    pub fn go_on(
        mut self,
        client: &Client,
        dir: &Path,
        cancel: CancelHandle,
        mut note: impl FnMut(Kept),
        progress: impl FnMut(&DownloadProgress) -> bool,
    ) -> Result<PathBuf, Stopped> {
        let Some(request) = self.request.clone() else {
            return Err(Stopped { why: "it cannot be asked for again".into(), partial: Some(self) });
        };
        let file = verified(self.part.as_deref(), self.identity.as_deref());
        if file.is_none() {
            self.part = None;
            self.identity = None;
            self.resume = None;
        }
        self.kept().into_iter().for_each(&mut note);
        let request = Request { cancel: Some(cancel), ..request };
        let partial = file.zip(self.resume.take());
        let fresh = |head: &Response, total| {
            let (part, file) = new_part(dir, &self.name).map_err(NetError::Io)?;
            // The profile writer may still have the old record when we crash.
            self.discard();
            self.identity = file.metadata().ok().as_ref().and_then(identity);
            self.part = Some(part);
            let out = DownloadFile::new(file, head, total);
            self.resume = out.checkpoint();
            self.kept().into_iter().for_each(&mut note);
            Ok(out)
        };
        match client.download_into(&request, partial, fresh, progress) {
            Ok(_) => self.finish(dir),
            Err(e) => {
                let why = e.status.map_or_else(|| e.to_string(), |s| format!("HTTP {s}"));
                self.resume = e.resume;
                Err(Stopped { why, partial: Some(self) })
            }
        }
    }

    /// Gives the file its mark and its name.
    fn finish(mut self, dir: &Path) -> Result<PathBuf, Stopped> {
        let done = (|| {
            let part = self.part.as_deref().ok_or("there is no file")?;
            let _file = verified(Some(part), self.identity.as_deref()).ok_or("the partial file changed")?;
            let dir = part.parent().unwrap_or(dir);
            mark(part)?;
            // An empty file holds the name, so that no other is replaced.
            let (path, _) = create_unique(dir, &self.name).map_err(|e| e.to_string())?;
            std::fs::rename(part, &path).map_err(|e| {
                let _ = std::fs::remove_file(&path);
                e.to_string()
            })?;
            Ok::<_, String>(path)
        })();
        match done {
            Ok(path) => {
                self.part = None;
                Ok(path)
            }
            Err(why) => Err(Stopped { why, partial: Some(self) }),
        }
    }
}

/// Has the system ask before it runs what is in the file.
#[cfg(target_os = "macos")]
pub fn mark(path: &Path) -> Result<(), String> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    // Downloaded by an application, not looked at yet.
    let value = format!("0081;{now:08x};Leanium;");
    let mut tool = std::process::Command::new("/usr/bin/xattr");
    let done = tool.args(["-w", "com.apple.quarantine", &value]).arg(path).stderr(std::process::Stdio::null()).status();
    match done {
        Ok(status) if status.success() => Ok(()),
        _ => Err("the file cannot be marked as downloaded".into()),
    }
}

#[cfg(not(target_os = "macos"))]
/// Nothing is known about that here.
pub fn mark(_: &Path) -> Result<(), String> {
    Ok(())
}

#[cfg(test)]
#[path = "download_tests.rs"]
mod tests;
