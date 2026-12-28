//! The page process's side of [`lean_ipc::favor`]: what the page asks of the
//! user, between the types of the engine and those of the messages, and files,
//! whose bytes the browser reads.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use lean_ipc::act::{MAX_PASTE, MAX_URL};
use lean_ipc::favor::{Ask, Deed, Favor, List, Marks, PlayerMark, Post, Question, Saved, ScrollMark, MAX_NAME, MAX_READ, MAX_SAVED};
use lean_ipc::frame_want::UNKNOWN;
use lean_paint::{Rect, Scrollbar};
use lean_shell::bars::Bar;
use lean_shell::controls::{PlayerControls, Playing};
use lean_shell::dialogs::{self, DialogKind};
use lean_shell::download::Save;
use lean_shell::session::{Command, Overlay, PickedFile, Update};

use crate::hand::led_by;

/// Most bytes of a file that a page has made.
pub const MAX_FILE: usize = 128 << 20;

/// What becomes of an update.
pub enum Outgoing {
    /// It is for the browser or the user to do.
    Favor(Favor),
    /// A file to be saved.
    File(File),
    /// A page that a script has made, to which the tab or a new one is led.
    Page(Page),
    /// A form whose body is too long for one message.
    Form(Post),
    /// One that cannot be sent, of which the user is told.
    Lost {
        /// What the page would call it.
        name: String,
        /// The number of the document that wants it.
        by: u32,
        /// It is too large; else there is something wrong with it.
        large: bool,
    },
    /// It cannot be sent from here.
    Nothing,
    /// It is none of these; see [`hand::tell`](crate::hand::tell).
    Other(Update),
}

/// A file that a script has made.
pub struct File {
    /// What the page would call it.
    pub name: String,
    /// Its content type.
    pub mime: String,
    /// All of it.
    pub bytes: Vec<u8>,
    /// The number of the document of the script.
    pub by: u32,
}

/// A page that a script has made.
pub struct Page {
    /// Its `blob:` address.
    pub url: String,
    /// Its content type.
    pub mime: String,
    /// All of it.
    pub bytes: Vec<u8>,
    /// The number of the document of the script.
    pub by: u32,
    /// It opens in a new tab.
    pub new_tab: bool,
    /// It takes the place of the page in the history.
    pub replace: bool,
}

impl Page {
    /// How the browser hears of it: the head, and the bytes after that.
    pub fn told(self) -> impl Iterator<Item = Saved> {
        let Page { url, mime, bytes, by, new_tab, replace } = self;
        let head = Saved::Page { url, mime, length: bytes.len() as u64, by, new_tab, replace };
        std::iter::once(head).chain(pieces(bytes))
    }
}

/// All of these bytes, one message after the other.
fn pieces(bytes: Vec<u8>) -> impl Iterator<Item = Saved> {
    let mut from = 0;
    std::iter::from_fn(move || {
        let piece = bytes.get(from..bytes.len().min(from + MAX_SAVED)).filter(|p| !p.is_empty())?.to_vec();
        from += piece.len();
        Some(Saved::Piece(piece))
    })
}

/// A numbered reply is always terminal, even when the file exceeds the transfer limit.
pub fn print_told(job: u64, result: Save) -> impl Iterator<Item = Saved> {
    let (head, bytes) = match result {
        Save::Failed { why, .. } => (Saved::PrintFailed { job, why }, Vec::new()),
        other => match outgoing(Update::Save(other)) {
            Outgoing::File(File { name, bytes, .. }) => {
                let length = bytes.len() as u64;
                (Saved::Printed { job, name, length }, bytes)
            }
            _ => (Saved::PrintFailed { job, why: "Could not transfer the printed file".into() }, Vec::new()),
        },
    };
    std::iter::once(head).chain(pieces(bytes))
}

#[test]
fn print_error_reaches_the_browser_with_its_number() {
    let error = Save::Failed { name: "page.pdf".into(), why: "budget".into() };
    assert_eq!(print_told(12, error).collect::<Vec<_>>(), [Saved::PrintFailed { job: 12, why: "budget".into() }]);
}

/// How the browser hears of a long form: the head, and its body after that.
pub fn form_told(mut post: Post) -> impl Iterator<Item = Saved> {
    let body = std::mem::take(&mut post.body);
    // No longer than `MAX_FILE`, see `outgoing`.
    let head = Saved::Form { post, length: u32::try_from(body.len()).unwrap_or(u32::MAX) };
    std::iter::once(head).chain(pieces(body))
}

fn area(r: &Rect) -> [f32; 4] {
    [r.x, r.y, r.width, r.height]
}

/// Sorts an update.
pub fn outgoing(update: Update) -> Outgoing {
    let favor = match update {
        Update::Popup(popup) => Some(Favor::List(popup.map(|p| List {
            area: area(&p.rect),
            fixed: p.fixed,
            selected: p.selected.and_then(|s| u32::try_from(s).ok()),
            options: p.options,
        }))),
        Update::Save(Save::Fetch(to)) => {
            let by = led_by(&to);
            let name = to.download.unwrap_or_default();
            if to.url.len() > MAX_PASTE {
                return long(&to.url, name, by);
            }
            (name.len() <= MAX_NAME).then_some(Favor::Save { url: to.url, name, by })
        }
        Update::Save(Save::Take(offer)) => {
            let Some(answer) = offer.take() else { return Outgoing::Nothing };
            let by = answer.document().unwrap_or(UNKNOWN);
            let name = answer.name().to_owned();
            return match answer.into_bytes(MAX_FILE) {
                Some((name, mime, bytes)) => Outgoing::File(File { name, mime, bytes, by }),
                None => Outgoing::Lost { name, by, large: true },
            };
        }
        Update::Save(Save::Failed { .. }) => None,
        Update::FindSelection(words) => Some(Favor::FindSelection(words)),
        Update::Found(f) => {
            let small = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
            Some(Favor::Found { count: small(f.count), more: f.more, at: f.at.filter(|&at| at < f.count).map(small) })
        }
        Update::Files { ask, multiple, folder } => Some(Favor::Files { ask, multiple, folder }),
        Update::Navigate { to, new_tab, replace } if to.post.as_ref().is_some_and(|b| !b.files.is_empty() || b.bytes.len() > MAX_PASTE) => {
            let by = led_by(&to);
            let post = to.post.and_then(|body| {
                // One that the browser does not know has no number: script has
                // made it, and it was too large. Then nothing is sent.
                let file = |(at, file): &(usize, PickedFile)| Some((u32::try_from(*at).ok()?, file.number()?));
                let files = body.files.iter().map(file).collect::<Option<Vec<_>>>()?;
                Some(Post { url: to.url, kind: body.kind, body: body.bytes, files, new_tab, replace, by })
            });
            return match post {
                Some(post) if post.fits() => Outgoing::Favor(Favor::Post(post)),
                Some(post) if post.fits_without_body() && post.body.len() <= MAX_FILE => Outgoing::Form(post),
                _ => Outgoing::Nothing,
            };
        }
        Update::Navigate { to, new_tab, replace } if to.initiator.as_ref().is_some_and(|by| by.made.is_some()) => {
            let by = led_by(&to);
            let made = to.initiator.and_then(|by| by.made);
            let page = made.and_then(|made| Some((made.mime().to_owned(), made.bytes()?)));
            return match page.filter(|p| p.1.len() <= MAX_FILE && to.url.len() <= MAX_URL) {
                Some((mime, bytes)) => Outgoing::Page(Page { url: to.url, mime, bytes, by, new_tab, replace }),
                None => Outgoing::Nothing,
            };
        }
        other => return Outgoing::Other(other),
    };
    favor.map_or(Outgoing::Nothing, Outgoing::Favor)
}

/// What is at an address that is too long to be sent: a `data:` link holds its
/// file, which goes as one that script has made.
fn long(url: &str, name: String, by: u32) -> Outgoing {
    match lean_net::decode_data_url(url, MAX_FILE) {
        Ok(Some(data)) => Outgoing::File(File { name, mime: data.mime, bytes: data.body, by }),
        Ok(None) => Outgoing::Lost { name, by, large: false },
        Err(_) => Outgoing::Lost { name, by, large: true },
    }
}

/// What is drawn over the page, but for scrollbars, see [`bars`].
pub fn marks(o: &Overlay) -> Marks {
    let all = |v: &[Rect]| v.iter().map(area).collect();
    Marks {
        service: o.service.clone(),
        fixed: o.fixed,
        caret: o.caret.as_ref().map(area),
        caret_ink: o.caret_ink,
        ink: o.ink,
        ring: o.ring.as_ref().map(area),
        selection: all(&o.selection),
        found: all(&o.found),
        found_now: all(&o.found_now),
        composed: all(&o.composed),
        players: o.players.iter().map(player).collect(),
        bars: Vec::new(),
    }
}

fn player(p: &PlayerControls) -> PlayerMark {
    let (now, small) = (p.now(), |v: f64| if v.is_finite() { v as f32 } else { 0.0 });
    let (at, duration, volume) = (small(now.at), small(now.duration), small(now.volume));
    PlayerMark { area: area(&p.rect), fixed: p.fixed, playing: now.playing, at, duration, volume }
}

/// The scrollbars of boxes in the page, as they are `now`. They differ with the
/// time, so the page looks for itself whether there is something to send.
pub fn bars(all: &[Bar], now: Instant) -> Vec<ScrollMark> {
    let one = |b: &Bar| ScrollMark {
        style: b.style,
        area: area(&b.shape.area),
        clip: area(&b.clip),
        content: b.shape.content,
        offset: b.shape.offset,
        vertical: b.shape.vertical,
        both: b.shape.both,
        wide: b.shape.wide,
        dark: b.shape.dark,
        fixed: b.fixed,
        held: b.held,
        age: u32::try_from(now.saturating_duration_since(b.since).as_millis()).unwrap_or(u32::MAX),
    };
    all.iter().map(one).collect()
}

fn bar(b: &ScrollMark, now: Instant) -> Bar {
    let rect = |[x, y, width, height]: [f32; 4]| Rect::new(x, y, width, height);
    let mut shape = Scrollbar::new(rect(b.area), b.vertical, b.content, b.offset);
    shape.thin = b.style.thin;
    shape.sizes = b.style.sizes;
    (shape.both, shape.wide, shape.dark) = (b.both, b.wide, b.dark);
    let since = now.checked_sub(Duration::from_millis(b.age.into())).unwrap_or(now);
    Bar { style: b.style, shape, clip: rect(b.clip), fixed: b.fixed, since, held: b.held }
}

/// The same back, in the browser.
pub fn overlay(m: Marks) -> Overlay {
    let rect = |[x, y, width, height]: [f32; 4]| Rect::new(x, y, width, height);
    let all = |v: Vec<[f32; 4]>| v.into_iter().map(rect).collect();
    let now = Instant::now();
    let player = |p: &PlayerMark| {
        let playing = Playing { playing: p.playing, at: p.at.into(), duration: p.duration.into(), volume: p.volume.into() };
        PlayerControls::of(rect(p.area), p.fixed, playing)
    };
    Overlay {
        service: m.service,
        fixed: m.fixed,
        caret: m.caret.map(rect),
        caret_ink: m.caret_ink,
        ink: m.ink,
        ring: m.ring.map(rect),
        selection: all(m.selection),
        found: all(m.found),
        found_now: all(m.found_now),
        composed: all(m.composed),
        bars: m.bars.iter().map(|b| bar(b, now)).collect(),
        players: m.players.iter().map(player).collect(),
    }
}

/// What the browser is told of a dialog.
pub fn question(q: dialogs::Question) -> Question {
    let ask = match q.kind {
        _ if q.leaves => Ask::Leave,
        DialogKind::Alert => Ask::Alert,
        DialogKind::Confirm => Ask::Confirm,
        DialogKind::Prompt => Ask::Prompt,
    };
    Question { number: q.number, ask, message: q.message, default: q.default, document: q.document.unwrap_or(UNKNOWN) }
}

/// The command of what the browser has said.
pub fn command(deed: Deed) -> Command {
    match deed {
        Deed::Choose(entry) => Command::Choose(entry.map(|e| e as usize)),
        Deed::Files { ask, files } => {
            let files = files.into_iter().map(|f| PickedFile::handed(f.number, f.name, f.size, f.modified)).collect();
            Command::Handed { ask, files }
        }
        Deed::FindSelection => Command::FindSelection,
        Deed::Find(words) => Command::Find(words),
        Deed::FindNext { back } => Command::FindNext { back },
        Deed::Print { job, keep, backgrounds, percent } => Command::PrintWith { job, keep, backgrounds, percent },
    }
}

type Waiting = HashMap<u64, SyncSender<Option<Vec<u8>>>>;

/// Threads of the page that wait for bytes of a file.
pub struct Reads {
    /// `None` once the browser is gone.
    open: Mutex<Option<Waiting>>,
    last: AtomicU64,
}

impl Default for Reads {
    fn default() -> Reads {
        Reads { open: Mutex::new(Some(HashMap::new())), last: AtomicU64::new(0) }
    }
}

impl Reads {
    fn lock(&self) -> MutexGuard<'_, Option<Waiting>> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The family that the system shows a script in, as the browser says. `ask` as in
    /// [`Reads::read`].
    pub fn family(&self, script: [u8; 4], language: Option<&str>, ask: impl Fn(u64, Favor) -> bool) -> Option<String> {
        let bytes = self.ask(Favor::Family { script, language: language.map(str::to_owned) }, ask)?;
        String::from_utf8(bytes).ok()
    }

    fn ask(&self, favor: Favor, ask: impl Fn(u64, Favor) -> bool) -> Option<Vec<u8>> {
        let number = self.last.fetch_add(1, Ordering::Relaxed) + 1;
        let (done, answer) = mpsc::sync_channel(1);
        self.lock().as_mut()?.insert(number, done);
        if !ask(number, favor) {
            return None;
        }
        answer.recv().ok()?
    }

    /// Fills `into` with the bytes of a file from `start` on. `ask` sends a
    /// question with a number; the thread waits for the answers.
    pub fn read(&self, file: u64, start: u64, into: &mut [u8], ask: impl Fn(u64, Favor) -> bool) -> bool {
        let mut at = start;
        for piece in into.chunks_mut(MAX_READ) {
            // No longer than `MAX_READ`.
            let length = piece.len() as u32;
            match self.ask(Favor::Read { file, start: at, length }, &ask) {
                Some(bytes) if bytes.len() == piece.len() => piece.copy_from_slice(&bytes),
                _ => return false,
            }
            at = at.saturating_add(u64::from(length));
        }
        true
    }

    /// The browser has answered.
    pub fn answer(&self, number: u64, bytes: Option<Vec<u8>>) {
        if let Some(done) = self.lock().as_mut().and_then(|open| open.remove(&number)) {
            let _ = done.send(bytes);
        }
    }

    /// The browser is gone: nobody waits any more.
    pub fn close(&self) {
        *self.lock() = None;
    }
}

#[cfg(test)]
mod tests {
    use lean_shell::session::{FormBody, Navigation};

    use super::*;

    fn form(files: Vec<(usize, PickedFile)>) -> Update {
        let post = Some(FormBody { kind: "multipart/form-data; boundary=b".into(), bytes: b"--b".to_vec(), files });
        let to = Navigation { post, ..Navigation::to("https://a.test/") };
        Update::Navigate { to, new_tab: false, replace: false }
    }

    #[test]
    fn files_of_a_form_go_by_number() {
        let ours = PickedFile::handed(7, "a".into(), 1, None);
        match outgoing(form(vec![(2, ours)])) {
            Outgoing::Favor(Favor::Post(post)) => assert_eq!(post.files, [(2, 7)]),
            _ => panic!("not sent"),
        }
        let path = PickedFile::new("/nowhere".into());
        assert!(matches!(outgoing(form(vec![(2, path)])), Outgoing::Nothing));
        assert!(matches!(outgoing(form(Vec::new())), Outgoing::Other(_)));
    }

    #[test]
    fn a_long_form_goes_in_pieces() {
        let long = |length: usize, files| {
            let body: Vec<u8> = (0..length).map(|i| (i % 251) as u8).collect();
            let post = Some(FormBody { kind: "text/plain".into(), bytes: body, files });
            outgoing(Update::Navigate { to: Navigation { post, ..Navigation::to("https://a.test/") }, new_tab: true, replace: false })
        };
        assert!(matches!(long(MAX_PASTE, Vec::new()), Outgoing::Other(_)));
        for files in [Vec::new(), vec![(MAX_PASTE + 1, PickedFile::handed(7, "a".into(), 1, None))]] {
            let places: Vec<_> = files.iter().map(|(at, _)| (*at as u32, 7)).collect();
            let Outgoing::Form(post) = long(MAX_PASTE + 1, files) else { panic!("not sent") };
            let mut told = form_told(post);
            match told.next() {
                Some(Saved::Form { post, length }) => {
                    assert!(post.body.is_empty() && post.new_tab && post.files == places && length as usize == MAX_PASTE + 1);
                }
                _ => panic!("no head"),
            }
            let mut body = Vec::new();
            for piece in told {
                let Saved::Piece(bytes) = piece else { panic!("no piece") };
                assert!(!bytes.is_empty() && bytes.len() <= MAX_SAVED);
                body.extend(bytes);
            }
            assert!(body.len() == MAX_PASTE + 1 && body.iter().enumerate().all(|(i, b)| usize::from(*b) == i % 251));
        }
        assert!(matches!(long(MAX_FILE + 1, Vec::new()), Outgoing::Nothing));
    }

    #[test]
    fn long_links_go_as_files() {
        let link = |url: String| outgoing(Update::Save(Save::Fetch(Navigation { download: Some("a.txt".into()), ..Navigation::to(url) })));
        assert!(matches!(link("data:,abc".into()), Outgoing::Favor(Favor::Save { .. })));
        match link(format!("data:text/plain;base64,{}", "YWJj".repeat(MAX_PASTE / 2))) {
            Outgoing::File(f) => {
                assert_eq!((f.name.as_str(), f.mime.as_str(), f.bytes.len()), ("a.txt", "text/plain", MAX_PASTE / 2 * 3));
            }
            _ => panic!("not sent"),
        }
        let bad = |url| matches!(link(url), Outgoing::Lost { large: false, .. });
        assert!(bad(format!("https://a.test/{}", "a".repeat(MAX_PASTE))) && bad(format!("data:;base64,{}", "@".repeat(MAX_PASTE))));
        assert!(matches!(long(&format!("data:,{}", "a".repeat(MAX_FILE + 1)), String::new(), 1), Outgoing::Lost { large: true, .. }));
    }

    #[test]
    fn marks_come_back_as_they_were() {
        let r = |x| Rect::new(x, 2.0, 3.0, 4.0);
        let from = Overlay {
            service: None,
            fixed: true,
            caret: Some(r(1.0)),
            caret_ink: [1, 2, 3, 4],
            ink: [5, 6, 7],
            ring: Some(r(2.0)),
            selection: vec![r(3.0)],
            found: vec![r(4.0), r(5.0)],
            found_now: vec![r(6.0)],
            composed: vec![r(7.0)],
            players: vec![PlayerControls::of(r(8.0), true, Playing { playing: true, at: 1.5, duration: 9.0, volume: 0.5 })],
            bars: Vec::new(),
        };
        assert_eq!(overlay(marks(&from)), from);
    }

    #[test]
    fn scrollbars_keep_their_age() {
        let now = Instant::now();
        let shape = Scrollbar {
            sizes: [11, 7],
            both: true,
            dark: true,
            ..Scrollbar::new(Rect::new(1.0, 2.0, 30.0, 40.0), true, 400.0, 12.0)
        };
        let old = Bar {
            style: lean_ipc::favor::BarStyle {
                sizes: shape.sizes,
                ..Default::default()
            },
            shape,
            clip: shape.area,
            fixed: true,
            since: now,
            held: false,
        };
        let later = now + Duration::from_millis(300);
        let all = bars(&[old], later);
        let [sent] = &all[..] else { panic!("one") };
        assert_eq!(sent.age, 300);
        // The clock of the other process has its own zero.
        let there = later + Duration::from_secs(1000);
        let back = bar(sent, there);
        assert_eq!(back, Bar { since: there - Duration::from_millis(300), ..old });
        assert_eq!(back.opacity(there + Duration::from_millis(100)), 1.0);
    }

    #[test]
    fn a_thread_gets_its_bytes() {
        let reads = Reads::default();
        let mut into = [0; 3];
        let ask = |number: u64, favor: Favor| {
            assert_eq!(favor, Favor::Read { file: 7, start: 4, length: 3 });
            reads.answer(number, Some(vec![1, 2, 3]));
            true
        };
        assert!(reads.read(7, 4, &mut into, ask));
        assert_eq!(into, [1, 2, 3]);
        let short = |number: u64, _: Favor| {
            reads.answer(number, Some(vec![1]));
            true
        };
        assert!(!reads.read(7, 4, &mut into, short));
        let family = |number: u64, favor: Favor| {
            assert_eq!(favor, Favor::Family { script: *b"Thai", language: None });
            reads.answer(number, Some(b"Thonburi".to_vec()));
            true
        };
        assert_eq!(reads.family(*b"Thai", None, family).as_deref(), Some("Thonburi"));
        reads.close();
        assert!(!reads.read(7, 4, &mut into, |_, _| true));
    }
}
