//! The browser's side of a page in a process of its own (`--page-processes`):
//! the broker. It stays on the thread that the page would have had. The browser
//! fetches the document, with its cookies and cache, and hands the bytes to
//! `leanium-page`; what comes back are pictures of rows of tiles, which go into
//! a [`Scene`] like those of a page in this process.
//!
//! What a page in a process of its own does not do yet: input, scrolling boxes,
//! boxes that are fixed or stick, timers after the first half second, anything
//! it would load itself, dark mode changes, freezing and memory figures.
//!
//! | from the window        | here                                        |
//! |------------------------|---------------------------------------------|
//! | `Command::Resize`      | laid out again in the page process          |
//! | all other commands     | dropped                                     |
//! | `FindLink`             | answered with "none"                        |
//! | `Part`                 | nothing to lose                             |
//! | `Freeze`               | refused                                     |
//! | `Relieve`              | dropped                                     |
//! | `Crash`                | ends the browser, as for a local page       |
//! | rows that are wanted   | painted in the page process                 |
//!
//! Sent to the window: `Loaded`, `Layout`, `Parting`, `Frozen`, `LinkRect`. A
//! file to save is taken care of before this.
//!
//! Nothing that the other process sends is believed beyond its size.

use std::io::{Read, Write};
use std::os::fd::AsFd;

use lean_ipc::control::{greet_while, Control, FromBrowser, FromHelper, Role, Sent, Welcome, PROTOCOL};
use lean_ipc::helper::Helper;
use lean_ipc::scene::{News, Painting, Pixels};
use lean_ipc::still::{Down, Laid, Open, Up, Window, BUILD, MAX_DATA, MAX_DOCUMENT};
use lean_ipc::{Port, Receiver, SendError};
use lean_paint::{FontContext, ImageStore, Sampling};

use super::*;

/// The program, next to this one.
const PROGRAM: &str = "leanium-page";
/// Time for the fence and the greeting, for a layout, and for a row.
const GREETING: Duration = Duration::from_secs(10);
const LAYOUT: Duration = Duration::from_secs(20);
const ROW: Duration = Duration::from_secs(10);
/// Most bytes of the pictures of one page. A longer page is cut off.
const ROOM: usize = 64 << 20;
/// Most bytes of what a page process prints that are passed on.
const MAX_SAID: usize = 64 << 10;
/// Time between two looks whether the page is still wanted.
const LOOK: Duration = Duration::from_millis(50);

/// Whether the page of this address gets a process of its own. The browser's
/// own pages do not.
pub(super) fn wants(url: &str) -> bool {
    let starts = |scheme: &str| url.get(..scheme.len()).is_some_and(|s| s.eq_ignore_ascii_case(scheme));
    starts("http://") || starts("https://")
}

fn told<E: std::fmt::Display>(error: E) -> String {
    error.to_string()
}

/// Passes on what a page process prints. It gets no file of the browser for
/// that, which may be a terminal that can be read and controlled; control
/// characters stay behind. Reads to the end, so the process never has to wait.
fn relay(mut from: impl Read, mut to: impl Write) {
    let (mut buffer, mut room) = ([0u8; 1024], MAX_SAID);
    loop {
        let read = match from.read(&mut buffer) {
            Ok(0) => return,
            Ok(read) => read,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return,
        };
        let said = buffer.get_mut(..read.min(room)).unwrap_or_default();
        room -= said.len();
        for byte in said.iter_mut() {
            if !matches!(*byte, b'\n' | b'\t' | b' '..=b'~') {
                *byte = b'?';
            }
        }
        // Where nobody can be told, it is still read.
        let _ = to.write_all(said);
    }
}

struct Process<'a> {
    /// Killed when this is dropped.
    _helper: Helper,
    port: Port,
    from: Receiver,
    /// Says when the page is not wanted any more; no wait goes on then.
    mailbox: &'a Mailbox,
}

impl<'a> Process<'a> {
    fn start(instance: u32, mailbox: &'a Mailbox) -> Result<Process<'a>, String> {
        let program = std::env::current_exe().map_err(told)?.with_file_name(PROGRAM);
        let (said, errors) = std::io::pipe().map_err(told)?;
        let none: &[&str] = &[];
        let (helper, socket) = Helper::start(&program, none, Some(errors.as_fd())).map_err(told)?;
        // Else the pipe would not end with the process.
        drop(errors);
        let thread = std::thread::Builder::new().name("page errors".into()).stack_size(64 << 10);
        thread.spawn(move || relay(said, std::io::stderr())).map_err(told)?;
        let (port, mut from) = lean_ipc::connect(socket, GREETING).map_err(told)?;
        let welcome = Welcome { protocol: PROTOCOL, build: BUILD, role: Role::Page, instance };
        greet_while(&port, &mut from, &welcome, GREETING, || !mailbox.lock().quit).map_err(told)?;
        Ok(Process { _helper: helper, port, from, mailbox })
    }

    fn send(&self, about: u64, message: Down) -> Result<(), String> {
        let message: FromBrowser<Down> = Sent::Own(message);
        let end = Instant::now() + GREETING;
        loop {
            match self.port.send(about, &message) {
                Err(SendError::Full) if Instant::now() < end && !self.mailbox.lock().quit => {
                    self.port.flush(LOOK);
                }
                sent => return sent.map_err(told),
            }
        }
    }

    fn next(&mut self, end: Instant) -> Result<(u64, Up), String> {
        let mailbox = self.mailbox;
        loop {
            let envelope = self.from.next_while::<FromHelper<Up>>(end, || !mailbox.lock().quit).map_err(told)?;
            let envelope = envelope.ok_or("the page process has ended")?;
            match envelope.message {
                Sent::Own(message) => return Ok((envelope.about, message)),
                Sent::Control(Control::Stop | Control::Grant(_) | Control::Cancel) => {}
            }
        }
    }

    fn laid(&mut self) -> Result<Laid, String> {
        match self.next(Instant::now() + LAYOUT)? {
            (_, Up::Laid(laid)) => Ok(laid),
            _ => Err("a picture that nobody asked for".into()),
        }
    }

    /// Asks for a row and returns its pixels, `width` * `height` of them.
    fn row(&mut self, row: u32, width: u32, height: u32) -> Result<Option<Vec<u8>>, String> {
        let about = u64::from(row) + 1;
        self.send(about, Down::Row(row))?;
        let mut painting = Painting::new((width, height));
        let end = Instant::now() + ROW;
        loop {
            let (number, message) = self.next(end)?;
            let Up::Picture(news) = message else { return Err("a layout that nobody asked for".into()) };
            if number != about {
                return Err("another row".into());
            }
            let picture = match news {
                News::Head(head) => painting.head(&head),
                News::Piece(bytes) => painting.piece(&bytes),
                News::Nothing => return Ok(None),
                News::Change(_) => return Err("a change that nobody asked for".into()),
            };
            if let Some(picture) = picture.map_err(told)? {
                return match picture.pixels {
                    Pixels::Plain => Ok(Some(picture.bytes)),
                    _ => Err("pixels that were not agreed on".into()),
                };
            }
        }
    }
}

/// A page that is shown, and its process.
struct Remote<'a> {
    id: PageId,
    process: Process<'a>,
    images: ImageStore,
    fonts: &'a FontContext,
}

/// The size of everything, cut to what is kept in memory.
fn geometry(laid: &Laid, scale: f32) -> Geometry {
    let (width, height) = laid.content;
    let row = width as usize * TILE as usize * 4;
    let rows = u32::try_from((ROOM / row.max(1)).max(1)).unwrap_or(u32::MAX);
    Geometry { content: (width, height.min(rows.saturating_mul(TILE))), scale, shift: 0 }
}

/// The rows of the first view.
fn first_rows(viewport: Viewport) -> std::ops::Range<u32> {
    let height = (viewport.height * viewport.device_pixel_ratio).ceil() as u32;
    0..height.div_ceil(TILE).saturating_add(1)
}

impl Remote<'_> {
    /// Gets a row and puts it into the scene. Returns whether it did.
    fn record(&mut self, scene: &Scene, row: u32) -> Result<bool, String> {
        let g = scene.geometry();
        if row >= g.content.1.div_ceil(TILE) || scene.is_fresh(row) {
            return Ok(false);
        }
        let (width, height) = (g.content.0, g.content.1.saturating_sub(row * TILE).min(TILE));
        let Some(mut rgba) = self.process.row(row, width, height)? else { return Ok(false) };
        // There is nothing below a page.
        rgba.chunks_exact_mut(4).for_each(|p| p[3] = 255);
        let id = self.images.add_rgba(width, height, rgba).map_err(told)?;
        let mut list = DisplayList::new();
        let css = |px: u32| px as f32 / g.scale;
        list.image(id, Rect::new(0.0, 0.0, css(width), css(height)), None, Sampling::Pixelated);
        let assets = RasterAssets::new(&list, self.fonts, &self.images);
        // The assets keep it; the next one gets another number.
        self.images.remove(id);
        scene.put(row, Band { list: Arc::new(list), assets, scale: g.scale, page: current_job() });
        Ok(true)
    }

    /// Makes a scene of a layout, with the rows of the first view.
    fn scene(&mut self, previous: Option<&Scene>, laid: &Laid, viewport: Viewport) -> Result<Arc<Scene>, String> {
        let geometry = geometry(laid, viewport.device_pixel_ratio);
        let scene = previous.map_or_else(|| Scene::new(geometry), |old| Scene::after(old, geometry));
        scene.put_layers(&[], None);
        for row in first_rows(viewport) {
            self.record(&scene, row)?;
        }
        Ok(Arc::new(scene))
    }

    fn layout(&self, scene: &Arc<Scene>, laid: &Laid, viewport: Viewport, url: &str, time: Duration) -> PageEvent {
        let g = scene.geometry();
        let css = |px: u32| px as f32 / g.scale;
        PageEvent::Layout(Box::new(LayoutInfo {
            layout: next_id(),
            scene: scene.clone(),
            viewport,
            content: (css(g.content.0), css(g.content.1)),
            content_px: g.content,
            background: 0xff00_0000 | laid.background,
            url: url.to_owned(),
            title: laid.title.clone(),
            anchor: None,
            overlay: Overlay::default(),
            failed: false,
            time,
        }))
    }
}

/// Shows the document in a process of its own, until the page is dropped. An
/// error means that nothing has been shown yet; the page is then never shown in
/// this process instead.
#[allow(clippy::too_many_arguments)]
pub(super) fn show(
    shared: &Shared,
    arrived: Arrived,
    mut viewport: Viewport,
    mailbox: &Mailbox,
    cancel: &Cancel,
    post: &Post,
    fonts: &mut Fonts,
) -> Result<(), String> {
    let started = Instant::now();
    let whole = arrived.into_whole(MAX_DOCUMENT)?;
    if cancel.is_cancelled() {
        return Ok(());
    }
    let url = whole.url.clone();
    let window = |v: Viewport| Window { width: v.width, height: v.height, scale: v.device_pixel_ratio };
    let process = Process::start(post.id as u32, mailbox)?;
    let length = u32::try_from(whole.bytes.len()).map_err(told)?;
    process.send(0, Down::Open(Open {
        url: whole.url,
        kind: whole.kind,
        charset: whole.charset,
        headers: whole.headers,
        window: window(viewport),
        dark: shared.dark.load(Ordering::Acquire),
        images: shared.session.load.load_images,
        length,
    }))?;
    for piece in whole.bytes.chunks(MAX_DATA) {
        process.send(0, Down::Data(piece.to_vec()))?;
    }
    let fonts = fonts.get_or_insert_with(FontContext::new);
    let mut remote = Remote { id: post.id, process, images: ImageStore::new(1 << 20), fonts };
    let mut laid = remote.process.laid()?;
    let mut scene = remote.scene(None, &laid, viewport)?;
    post.send(PageEvent::Loaded);
    let event = remote.layout(&scene, &laid, viewport, &url, started.elapsed());
    let mut layout = match &event {
        PageEvent::Layout(info) => info.layout,
        _ => 0,
    };
    post.send(event);

    // After a fault the process is gone and what is on screen stays.
    let mut remote = Some(remote);
    let fail = |remote: &mut Option<Remote<'_>>, why: String| {
        if let Some(gone) = remote.take().filter(|_| !mailbox.lock().quit) {
            eprintln!("leanium-window: the process of page {} is given up: {why}", gone.id);
        }
    };
    loop {
        let (request, rows) = {
            let mut s = mailbox.lock();
            loop {
                if s.quit {
                    return Ok(());
                }
                s.news = false;
                if !s.requests.is_empty() || !s.wanted.1.is_empty() {
                    break;
                }
                s.quiet = true;
                s = mailbox.wake.wait(s).unwrap_or_else(|e| e.into_inner());
            }
            s.quiet = false;
            let request = s.requests.pop_front();
            let mut rows = Vec::new();
            if request.is_none() {
                if s.wanted.0 == layout {
                    rows.append(&mut s.wanted.1);
                } else {
                    s.wanted.1.clear();
                }
            }
            (request, rows)
        };
        if let Some((number, request)) = request {
            match request {
                Request::Session(Command::Resize(to)) => {
                    viewport = to;
                    let done = remote.as_mut().map(|r| {
                        r.process.send(0, Down::Resize(window(to)))?;
                        let laid = r.process.laid()?;
                        let scene = r.scene(Some(&scene), &laid, to)?;
                        let event = r.layout(&scene, &laid, to, &url, Duration::ZERO);
                        Ok::<_, String>((laid, scene, event))
                    });
                    match done {
                        Some(Ok((new_laid, new_scene, event))) => {
                            (laid, scene) = (new_laid, new_scene);
                            if let PageEvent::Layout(info) = &event {
                                layout = info.layout;
                            }
                            post.send(event);
                        }
                        Some(Err(why)) => fail(&mut remote, why),
                        None => {}
                    }
                }
                Request::Session(_) | Request::Relieve(_) => {}
                Request::FindLink(_) => post.send(PageEvent::LinkRect(None)),
                Request::Part => post.send(PageEvent::Parting(None, Vec::new())),
                Request::Freeze(_) => post.send(PageEvent::Frozen(false)),
                Request::Crash => std::process::abort(),
            }
            mailbox.lock().done = number;
            continue;
        }
        let mut any = false;
        for row in rows {
            let Some(r) = remote.as_mut() else { break };
            match r.record(&scene, row) {
                Ok(put) => any |= put,
                Err(why) => fail(&mut remote, why),
            }
        }
        if any {
            scene.announce();
            (post.waker)();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_page_prints_cannot_drive_a_terminal() {
        let mut to = Vec::new();
        relay(&b"ok\n\x1b]0;title\x07\r\xc2\x9b"[..], &mut to);
        assert_eq!(to, b"ok\n?]0;title????");
        to.clear();
        relay(std::io::repeat(b'a').take(1 << 20), &mut to);
        assert_eq!(to.len(), MAX_SAID);
    }
}
