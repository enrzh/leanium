//! Frames of another site than the page around them, in a process of their own:
//! what `leanium-page` does if its first message is about one, see
//! `lean_ipc::far_frame`. The browser's side is `page::remote::far`.
//!
//! Also how the picture of such a frame comes below what covers it. The process
//! of the page never has that picture. It paints twice, with black and with white
//! where the frame is ([`cover`]); from the two follows how much of each pixel is
//! the frame. The browser puts the picture there ([`Under::lay`]). A far frame that has
//! some itself does the same.
//!
//! What is not painted in a document stays see-through. Ordinary rows can supply a
//! [`backdrop`] for direct frames. Otherwise the browser uses the page color ([`ground`]).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

use lean_ipc::favor::{Deed, Favor, Marks, Saved, MAX_SAVED};
use lean_ipc::far_frame::{Near, Opened, State, Word, MAX_CHUNK, MAX_FRAMES, MAX_PIXELS, EVERY_FRAME};
use lean_ipc::still::{Down, Up, Window, MAX_DOCUMENT};
use lean_ipc::turn::{back, Turn};
use lean_net::Client;
use lean_paint::{Color, DeviceRect, DisplayList, Rasterizer, Rect};
use lean_shell::bars::Bar;
use lean_shell::controls::PlayerControls;
use lean_shell::dialogs::Dialogs;
use lean_shell::far::{FarNews, FarPage, FarPicture};
use lean_shell::session::{supply, Overlay, SessionOptions, Supply, Update};

use crate::brush::Brush;
use crate::favors::{self, File, Outgoing};
use crate::hand;

mod controls;

/// Turns the picture `black` of a part of a page, with black where far frames are,
/// into one without them: what is over them stays. `white` is the same part with white
/// there. Both are RGBA, premultiplied.
pub fn cover(black: &mut [u8], white: &[u8]) {
    for (b, w) in black.chunks_exact_mut(4).zip(white.chunks_exact(4)) {
        let through = (0..3).map(|i| w[i].saturating_sub(b[i])).max().unwrap_or(0);
        b[3] = b[3].saturating_sub(through);
    }
}

/// Recover the opaque backdrop from the page painted without its frames.
/// The black pass already contains the foreground, so only the difference
/// comes from behind. Ignore pixels outside holes to keep runs cheap to pack.
/// Returns false when the ordinary page color is enough.
pub fn backdrop(over: &[u8], behind: &mut [u8], page: [u8; 3]) -> bool {
    let mut needed = false;
    for (front, back) in over.chunks_exact(4).zip(behind.chunks_exact_mut(4)) {
        let through = 255 - u32::from(front[3]);
        if through == 0 {
            back.fill(0);
            continue;
        }
        for i in 0..3 {
            let part = u32::from(back[i].saturating_sub(front[i]));
            needed |= part != (u32::from(page[i]) * through + 127) / 255;
            back[i] = ((part * 255 + through / 2) / through).min(255) as u8;
        }
        back[3] = 255;
    }
    needed
}

/// How a pixel of the page leads to one of the picture below it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Lead {
    /// One for one, from the top left corner.
    Straight,
    /// The frame is turned or scaled.
    Turned {
        /// Where its top left corner is.
        corner: [f32; 2],
        /// Its own size, in pixels of the page.
        size: [f32; 2],
        /// What leads back to that, as in `lean_ipc::turn::back`.
        back: [f32; 4],
    },
    /// Nothing of it is seen: it is on its edge.
    Nowhere,
}

impl Lead {
    /// For a frame that is turned around its top left corner, all in pixels of the page.
    pub fn of(turn: Option<Turn>, corner: [f32; 2], size: [f32; 2]) -> Lead {
        match back(turn) {
            _ if turn.is_none() => Lead::Straight,
            Some(back) if size.iter().all(|v| *v > 0.0) => Lead::Turned { corner, size, back },
            _ => Lead::Nowhere,
        }
    }
}

/// The color between four pixels of a picture, `at` in pixels of it. Beyond the edge it is
/// that of the edge.
fn between((width, height, pixels): (u32, u32, &[u8]), at: [f32; 2]) -> [u8; 4] {
    if width == 0 || height == 0 {
        return [0; 4];
    }
    let axis = |at: f32, size: u32| {
        let at = (at - 0.5).clamp(0.0, (size - 1) as f32);
        let from = at as usize;
        (from, (from + 1).min(size as usize - 1), ((at - from as f32) * 256.0) as u32)
    };
    let ((left, right, dx), (top, bottom, dy)) = (axis(at[0], width), axis(at[1], height));
    let px = |x: usize, y: usize| {
        let at = (y * width as usize + x) * 4;
        pixels.get(at..at + 4).map_or([0; 4], |p| [p[0], p[1], p[2], p[3]].map(u32::from))
    };
    let (a, b, c, d) = (px(left, top), px(right, top), px(left, bottom), px(right, bottom));
    std::array::from_fn(|i| {
        let (up, down) = (a[i] * (256 - dx) + b[i] * dx, c[i] * (256 - dx) + d[i] * dx);
        ((up * (256 - dy) + down * dy + (1 << 15)) >> 16) as u8
    })
}

/// A picture that belongs below a part of a page. In device pixels of that part.
#[derive(Clone, Copy)]
pub struct Under<'a> {
    /// Where the frame is: left, top, width and height. If it is turned, only `lead` counts.
    pub area: [i64; 4],
    /// The part of that which is seen, as it may be in another frame.
    pub clip: [i64; 4],
    /// Which of its pixels is where.
    pub lead: Lead,
    /// Width, height and pixels (RGBA) of what it shows, from its top left corner.
    /// Without one it is grey.
    pub picture: Option<(u32, u32, &'a [u8])>,
}

impl Under<'_> {
    /// Puts the frame below the part `over`, `width` pixels wide, which has less than
    /// full alpha where the frame is seen. What is seen through that too stays so.
    pub fn lay(&self, over: &mut [u8], width: u32) {
        let [left, top, wide, high] = self.area;
        let has = |from: i64, size: i64, at: i64| (0..size).contains(&at.saturating_sub(from));
        let row = width as usize * 4;
        if row == 0 {
            return;
        }
        match self.lead {
            Lead::Straight => {}
            Lead::Turned { corner, size, back } => return self.lay_turned(over, row, (corner, size, back)),
            Lead::Nowhere => return,
        }
        // Only where it is: a frame that moves comes with each picture of the screen.
        let first = left.max(self.clip[0]).clamp(0, width.into());
        let last = left.saturating_add(wide).min(self.clip[0].saturating_add(self.clip[2])).clamp(first, width.into());
        for (y, line) in over.chunks_exact_mut(row).enumerate() {
            let down = (y as i64).saturating_sub(top);
            if !(0..high).contains(&down) || !has(self.clip[1], self.clip[3], y as i64) {
                continue;
            }
            for (x, to) in line[first as usize * 4..last as usize * 4].chunks_exact_mut(4).enumerate() {
                let right = (first + x as i64).saturating_sub(left);
                let through = 255 - u32::from(to[3]);
                if through == 0 {
                    continue;
                }
                let color = match self.picture {
                    Some((w, h, pixels)) if right < i64::from(w) && down < i64::from(h) => {
                        let at = (down as usize * w as usize + right as usize) * 4;
                        pixels.get(at..at + 4).map_or([0; 4], |p| [p[0], p[1], p[2], p[3]])
                    }
                    // A frame that has just grown shows nothing there until its next one.
                    Some(_) => [0; 4],
                    None => [0xe0, 0xe0, 0xe0, 255],
                };
                blend(to, color, through);
            }
        }
    }
}

impl Under<'_> {
    fn lay_turned(&self, over: &mut [u8], row: usize, (corner, size, [a, b, c, d]): ([f32; 2], [f32; 2], [f32; 4])) {
        let [left, top, wide, high] = self.clip;
        let along = |from: i64, size: i64, most: usize| {
            let end = |at: i64| at.clamp(0, most as i64) as usize;
            // The edges are smooth, so there is something of it in the next pixel.
            (end(from.saturating_sub(1)), end(from.saturating_add(size).saturating_add(1)))
        };
        let (from, to) = along(left, wide, row / 4);
        let (first, last) = along(top, high, over.len() / row);
        for (y, line) in over.chunks_exact_mut(row).enumerate().take(last).skip(first) {
            for (x, to) in line.chunks_exact_mut(4).enumerate().take(to).skip(from) {
                let through = 255 - u32::from(to[3]);
                if through == 0 {
                    continue;
                }
                let (dx, dy) = (x as f32 + 0.5 - corner[0], y as f32 + 0.5 - corner[1]);
                // From 0 to 1 over the frame, and as much more as a pixel of the page is.
                let at = [(a * dx + c * dy) / size[0], (b * dx + d * dy) / size[1]];
                let more = [(a.abs() + c.abs()) / size[0], (b.abs() + d.abs()) / size[1]];
                if !(0..2).all(|i| at[i] >= -more[i] && at[i] <= 1.0 + more[i]) {
                    continue;
                }
                let color = match self.picture {
                    Some(picture) => between(picture, [at[0] * picture.0 as f32, at[1] * picture.1 as f32]),
                    None => [0xe0, 0xe0, 0xe0, 255],
                };
                blend(to, color, through);
            }
        }
    }
}

fn blend(to: &mut [u8], under: [u8; 4], through: u32) {
    for (to, under) in to.iter_mut().zip(under) {
        *to = to.saturating_add(((u32::from(under) * through + 127) / 255) as u8);
    }
}

/// Puts a color (RGB) below all that is still seen through.
pub fn ground(over: &mut [u8], color: [u8; 3]) {
    for to in over.chunks_exact_mut(4) {
        let through = 255 - u32::from(to[3]);
        if through > 0 {
            blend(to, [color[0], color[1], color[2], 255], through);
            to[3] = 255;
        }
    }
}

/// Sends to the browser and waits for room.
type Send = Arc<dyn Fn(u64, Up) -> Result<(), String> + std::marker::Send + Sync>;

/// One frame.
struct Room {
    /// Where the bytes of its document go as long as that arrives.
    supply: Option<Supply>,
    /// `None` if it could not be shown.
    page: Option<FarPage>,
    window: Window,
    /// The browser has not taken in the last picture.
    awaiting: bool,
    /// What it shows, whether the browser is to have a picture of that, and how many pixels
    /// that has for one of the screen.
    last: Option<FarPicture>,
    is_new: bool,
    detail: f32,
    transformed: bool,
    fade: Option<Instant>,
    /// It is close to what the user sees. Else the browser wants no pictures.
    shown: bool,
    /// It has said what it shows.
    painted: bool,
    /// The page is printed: which time, with how many pixels for a CSS pixel, and how large
    /// the frame was then, which the browser goes by.
    paper: Option<(u32, f32, Window)>,
    /// The last state that the page has told, and what the browser knows.
    state: State,
    told: Option<State>,
    /// What was sent last of what is drawn over the frame.
    bars: Vec<Bar>,
    players: Vec<PlayerControls>,
    found: [Vec<Rect>; 2],
}

/// All frames that this process shows, by the numbers that the browser gave them.
pub struct Rooms {
    all: BTreeMap<u32, Room>,
    /// All documents of the page, as the browser has told last.
    around: Vec<Near>,
    client: Arc<Client>,
    dialogs: Dialogs,
    ring: Arc<dyn Fn() + std::marker::Send + Sync>,
    send: Send,
    brush: Brush,
}

impl Rooms {
    /// `ring` is called on any thread when there is something to
    /// [`tell`](Self::tell).
    pub fn new(client: Arc<Client>, dialogs: Dialogs, ring: Arc<dyn Fn() + std::marker::Send + Sync>, send: Send) -> Rooms {
        Rooms { all: BTreeMap::new(), around: Vec::new(), client, dialogs, ring, send, brush: Brush::default() }
    }

    /// When to call [`rest`](Self::rest), if nothing comes until then.
    pub fn due(&self) -> Option<Instant> {
        self.brush.due().into_iter().chain(self.all.values().filter_map(|room| room.fade)).min()
    }

    /// Lets go of what only painting needs, if there was none for a while.
    pub fn rest(&self) {
        self.brush.rest(Instant::now());
    }

    /// Takes in what the browser says.
    pub fn hear(&mut self, about: u64, message: Down) -> Result<(), String> {
        if let Down::Deed(deed @ (Deed::Files { .. } | Deed::Find(_) | Deed::FindNext { .. })) = message {
            if let Some(room) = u32::try_from(about).ok().and_then(|n| self.all.get_mut(&n)) {
                room.told = None;
                if let Some(page) = &mut room.page {
                    page.command(0, favors::command(deed));
                }
            }
            return Ok(());
        }
        let Down::Far(word) = message else { return Err("something about a page, of which there is none".into()) };
        let number = u32::try_from(about).map_err(|_| "a frame that cannot be")?;
        match word {
            Word::Around(all) if number == EVERY_FRAME => {
                for room in self.all.values_mut() {
                    room.told = None;
                    if let Some(page) = &mut room.page {
                        page.hear(Word::Around(all.clone()));
                    }
                }
                self.around = all;
                Ok(())
            }
            Word::Open(opened) => {
                if self.all.contains_key(&number) || self.all.len() >= MAX_FRAMES {
                    return Err("a second document for a frame".into());
                }
                let room = self.begin(number, *opened);
                self.all.insert(number, room);
                Ok(())
            }
            Word::Bytes(bytes) => {
                if let Some(supply) = self.all.get_mut(&number).and_then(|r| r.supply.as_mut()) {
                    supply.push(bytes);
                }
                Ok(())
            }
            Word::All(why) => {
                if let Some(mut supply) = self.all.get_mut(&number).and_then(|r| r.supply.take()) {
                    supply.end(why.map_or(Ok(()), Err));
                }
                Ok(())
            }
            Word::Close => {
                self.all.remove(&number);
                Ok(())
            }
            other => {
                // It may be closed by now.
                let Some(room) = self.all.get_mut(&number) else { return Ok(()) };
                match other {
                    Word::Taken => room.awaiting = false,
                    Word::Paper(job, scale) => room.paper = Some((job, scale, room.window)),
                    Word::Detail(times, transformed) => {
                        let times = if times.is_finite() { times.clamp(0.25, 4.0) } else { 1.0 };
                        room.is_new |= room.last.is_some() && (room.detail, room.transformed) != (times, transformed);
                        (room.detail, room.transformed) = (times, transformed);
                    }
                    word => {
                        match &word {
                            Word::Relieve(critical) => self.brush.let_go(*critical),
                            Word::Size(window) => room.window = *window,
                            // The browser has forgotten the last one.
                            Word::Shown(on) => {
                                room.is_new |= *on && !room.shown && room.last.is_some();
                                room.shown = *on;
                            }
                            // Painted anew as soon as somebody looks.
                            Word::Visible(false) => (room.last, room.is_new, room.painted) = (None, false, false),
                            _ => {}
                        }
                        room.told = None;
                        if let Some(page) = &mut room.page {
                            obey(page, word);
                        }
                    }
                }
                Ok(())
            }
        }
    }

    /// Shows the document of a frame, whose bytes come after this.
    fn begin(&mut self, number: u32, mut opened: Opened) -> Room {
        let window = opened.window;
        let state = State { busy: true, ..State::default() };
        let mut room = Room { supply: None, page: None, window, awaiting: false, last: None, is_new: false, detail: 1.0, transformed: false, fade: None, shown: false, painted: false, paper: None, state, told: None, bars: Vec::new(), players: Vec::new(), found: Default::default() };
        let (supply, body) = supply(MAX_DOCUMENT);
        opened.around.clone_from(&self.around);
        let mut options = SessionOptions::default();
        options.load.dialogs = self.dialogs.clone();
        let send = self.send.clone();
        let write = move |letter| send(u64::from(number), Up::Far(Word::Letter(Box::new(letter)))).is_ok();
        match FarPage::open(&self.client, options, number, opened, body, self.ring.clone(), write) {
            Ok(page) => (room.page, room.supply) = (Some(page), Some(supply)),
            Err(why) => {
                eprintln!("leanium-page: a frame stays empty: {why}");
                room.state = State { loads: 1, settled: true, ..State::default() };
            }
        }
        room
    }

    /// Says what is new of the frames, and sends their pictures.
    pub fn tell(&mut self) -> Result<(), String> {
        for (&number, room) in &mut self.all {
            let say = |word| (self.send)(u64::from(number), Up::Far(word));
            if let Some(page) = &mut room.page {
                for news in page.look() {
                    match news {
                        FarNews::Word(Word::State(state)) => room.state = state,
                        FarNews::Word(word) => say(word)?,
                        FarNews::Unused(command) => {
                            if let Some(act) = hand::act(&command) {
                                say(Word::Act(0, act))?;
                            }
                        }
                        FarNews::Update(update) => {
                            for message in said(update) {
                                (self.send)(u64::from(number), message)?;
                            }
                        }
                    }
                }
                let (bars, players, found) = (page.bars(), page.players(), page.found());
                let changed = bars != room.bars || players != room.players;
                room.is_new |= room.transformed && changed && room.last.is_some();
                if changed || found != room.found {
                    let [all, now] = found.clone();
                    let marks = favors::marks(&Overlay { players: players.clone(), found: all, found_now: now, ..Overlay::default() });
                    let marks = Marks { bars: favors::bars(&bars, Instant::now()), ..marks };
                    (self.send)(u64::from(number), Up::Favor(Favor::Marks(marks)))?;
                    (room.bars, room.players, room.found) = (bars, players, found);
                }
                let now = Instant::now();
                if room.fade.is_some_and(|at| at <= now) {
                    room.fade = None;
                    room.is_new |= room.last.is_some();
                }
                if !room.awaiting {
                    if let Some(picture) = page.picture() {
                        (room.last, room.is_new, room.painted) = (picture, true, true);
                    }
                    if room.shown && std::mem::take(&mut room.is_new) {
                        let mut picture = room.last.as_ref().and_then(|last| render(self.brush.take(), last, room.window, room.detail));
                        room.fade = None;
                        if let Some(image) = picture.as_mut().filter(|_| room.transformed) {
                            let scale = room.window.scale * room.detail;
                            controls::paint(image, scale, &room.players, &room.bars, now);
                            room.fade = room.bars.iter().filter_map(|bar| bar.changes_at(now)).min();
                        }
                        send_picture(&say, picture, Word::Picture)?;
                        room.awaiting = true;
                    }
                }
            }
            // One that has nothing to show yet has a moment to change that.
            if let Some((job, scale, window)) = room.paper.take_if(|_| room.painted || room.page.is_none()) {
                let detail = scale / window.scale.max(0.01);
                let picture = room.last.as_ref().and_then(|last| render(self.brush.take(), last, window, detail));
                send_picture(&say, picture, |width, height| Word::Printed(job, width, height))?;
            }
            // It is not at rest before the browser has what there is to see.
            let state = State { busy: room.state.busy || room.awaiting, ..room.state };
            if room.told != Some(state) {
                say(Word::State(state))?;
                room.told = Some(state);
            }
        }
        Ok(())
    }
}

/// Says a picture, whose size comes with `head`. Without one it is a pixel of nothing.
fn send_picture(say: &impl Fn(Word) -> Result<(), String>, picture: Option<(u32, u32, Vec<u8>)>, head: impl Fn(u32, u32) -> Word) -> Result<(), String> {
    let (width, height, pixels) = picture.unwrap_or((1, 1, vec![0; 4]));
    say(head(width, height))?;
    pixels.chunks(MAX_CHUNK).try_for_each(|piece| say(Word::Pixels(piece.to_vec())))
}

/// Makes the picture of what a frame shows, with `detail` pixels for one of the screen.
fn render(rasterizer: &Rasterizer, picture: &FarPicture, window: Window, detail: f32) -> Option<(u32, u32, Vec<u8>)> {
    let FarPicture { list, white, assets, at } = picture;
    let window = Window { scale: window.scale * detail, ..window };
    let (width, height) = size(window)?;
    let px = |v: f32| (v * window.scale).round() as i32;
    let region = DeviceRect { x: px(at.x), y: px(at.y), width, height };
    let render = |list: &DisplayList| {
        let pixmap = rasterizer.render_region(list, assets, window.scale, Color::rgba(0, 0, 0, 0), region).ok()?;
        Some(pixmap.data().to_vec())
    };
    let mut pixels = render(list)?;
    if let Some(white) = white {
        // The browser has the rest of the picture.
        cover(&mut pixels, &render(white)?);
    }
    Some((width, height, pixels))
}

/// The size of the picture of a frame, if it is not too large for one.
fn size(window: Window) -> Option<(u32, u32)> {
    let px = |v: f32| ((v * window.scale).round() as u32).max(1);
    let (width, height) = (px(window.width), px(window.height));
    (u64::from(width) * u64::from(height) <= u64::from(MAX_PIXELS)).then_some((width, height))
}

fn obey(page: &mut FarPage, word: Word) {
    match word {
        Word::Act(turn, act) => page.command(turn, hand::command(act)),
        other => page.hear(other),
    }
}

/// How an update is told, if the browser does anything about it for a far frame.
fn said(update: Update) -> Vec<Up> {
    match favors::outgoing(update) {
        Outgoing::Favor(Favor::List(list)) => vec![Up::Far(Word::List(list))],
        Outgoing::Favor(favor @ (Favor::Files { .. } | Favor::Save { .. } | Favor::Found { .. } | Favor::Post(_))) => vec![Up::Favor(favor)],
        Outgoing::Lost { name, by, large } => vec![Up::Saved(Saved::Lost { name, by, large })],
        Outgoing::File(File { name, mime, bytes, by }) => {
            let head = Saved::Head { name, mime, length: bytes.len() as u64, by };
            let pieces = bytes.chunks(MAX_SAVED).map(|piece| Saved::Piece(piece.to_vec()));
            std::iter::once(head).chain(pieces).map(Up::Saved).collect()
        }
        Outgoing::Form(post) => favors::form_told(post).map(Up::Saved).collect(),
        // What a far frame has made does not get to a tab yet.
        Outgoing::Favor(_) | Outgoing::Page(_) | Outgoing::Nothing => Vec::new(),
        Outgoing::Other(update) => hand::tell(update).map(|tell| Up::Far(Word::Tell(tell))).into_iter().collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `color` with `alpha` over what is below, as a page paints it.
    fn over(below: u8, color: u8, alpha: u32) -> u8 {
        ((u32::from(color) * alpha + u32::from(below) * (255 - alpha) + 127) / 255) as u8
    }

    #[test]
    fn a_backdrop_does_not_repeat_the_foreground() {
        let over = [128, 0, 0, 128, 0, 0, 0, 255];
        let mut behind = [128, 127, 0, 255, 0, 0, 0, 255];
        assert!(!backdrop(&over, &mut behind.clone(), [0, 255, 0]));
        assert!(backdrop(&over, &mut behind, [255; 3]));
        assert_eq!(behind, [0, 255, 0, 255, 0, 0, 0, 0]);
    }

    #[test]
    fn what_covers_a_frame_stays_on_top() {
        // Four pixels: beside the frame, only the frame, half covered with red, and
        // covered with red.
        let covers = [(200, 255), (0, 0), (255, 128), (255, 255)];
        let paint = |below: u8| covers.iter().flat_map(|&(red, a)| [over(below, red, a), over(below, 0, a), over(below, 0, a), 255]).collect::<Vec<u8>>();
        let (mut row, white) = (paint(0), paint(255));
        cover(&mut row, &white);
        assert_eq!(row.chunks(4).map(|p| p[3]).collect::<Vec<_>>(), [255, 0, 128, 255]);
        let blue: Vec<u8> = [0, 0, 255, 255].repeat(4);
        let area = [1, 0, 3, 1];
        Under { area, clip: area, lead: Lead::Straight, picture: Some((4, 1, &blue)) }.lay(&mut row, 4);
        assert_eq!(&row[..8], [200, 0, 0, 255, 0, 0, 255, 255]);
        assert_eq!((&row[8..11], &row[12..]), (&[128, 0, 127][..], &[255, 0, 0, 255][..]));
    }

    #[test]
    fn a_frame_is_seen_only_where_it_is() {
        let mut part = vec![0; 4 * 4 * 2];
        let red = [255, 0, 0, 255];
        // It begins above and left of the part, and its picture is still too small.
        let whole = [-1, -1, 4, 2];
        Under { area: whole, clip: whole, lead: Lead::Straight, picture: Some((3, 2, &red.repeat(6))) }.lay(&mut part, 4);
        let px = |i: usize| [part[i * 4], part[i * 4 + 1], part[i * 4 + 2], part[i * 4 + 3]];
        assert_eq!([px(0), px(1), px(2), px(3), px(4)], [red, red, [0; 4], [0; 4], [0; 4]]);
        let (far, all) = ([i64::MIN, i64::MIN, i64::MAX, i64::MAX], [0, 0, 4, 2]);
        Under { area: far, clip: far, lead: Lead::Straight, picture: None }.lay(&mut part, 4);
        Under { area: all, clip: all, lead: Lead::Straight, picture: None }.lay(&mut part, 0);
        assert_eq!(&part[12..16], [0; 4]);
        // Only a part of it is seen in the frame around it.
        Under { area: all, clip: [3, 0, 9, 1], lead: Lead::Straight, picture: None }.lay(&mut part, 4);
        assert_eq!((&part[12..16], &part[16..20]), (&[0xe0, 0xe0, 0xe0, 255][..], &[0; 4][..]));
    }

    #[test]
    fn a_frame_that_paints_no_ground_is_seen_through() {
        // Half covered by the page with black, and half red itself.
        let mut part = vec![0, 0, 0, 128];
        let area = [0, 0, 1, 1];
        Under { area, clip: area, lead: Lead::Straight, picture: Some((1, 1, &[128, 0, 0, 128])) }.lay(&mut part, 1);
        assert_eq!(part, [64, 0, 0, 192]);
        ground(&mut part, [0, 0, 255]);
        assert_eq!(part, [64, 0, 63, 255]);
        ground(&mut part, [255, 255, 255]);
        assert_eq!(part, [64, 0, 63, 255]);
    }

    #[test]
    fn a_frame_that_is_too_large_has_no_picture() {
        assert_eq!(size(Window { width: 300.0, height: 150.0, scale: 2.0 }), Some((600, 300)));
        assert_eq!(size(Window { width: 32_768.0, height: 32_768.0, scale: 8.0 }), None);
    }

    #[test]
    fn a_turned_frame_is_below_its_hole() {
        // Two by one pixels, red and green, a quarter to the right: one below the other.
        let mut part = vec![0; 3 * 3 * 4];
        let picture = [[255, 0, 0, 255], [0, 255, 0, 255]].concat();
        let lead = Lead::of(Turn::new([0.0, 1.0, -1.0, 0.0]), [2.0, 0.0], [2.0, 1.0]);
        // The page covers all but the hole.
        for (i, p) in part.chunks_mut(4).enumerate() {
            p[3] = if i % 3 == 1 && i < 6 { 0 } else { 255 };
        }
        Under { area: [0; 4], clip: [1, 0, 1, 2], lead, picture: Some((2, 1, &picture)) }.lay(&mut part, 3);
        assert_eq!((&part[4..8], &part[16..20]), (&picture[..4], &picture[4..]));
        assert_eq!((&part[..4], &part[28..32]), (&[0, 0, 0, 255][..], &[0, 0, 0, 255][..]));
        // Twice as large, from a picture that is as large as that already.
        let lead = Lead::of(Turn::new([2.0, 0.0, 0.0, 2.0]), [0.0, 0.0], [1.0, 1.0]);
        let mut part = vec![0; 2 * 2 * 4];
        let picture: Vec<u8> = (0..4).flat_map(|i| [i * 50, 0, 0, 255]).collect();
        Under { area: [0; 4], clip: [0, 0, 2, 2], lead, picture: Some((2, 2, &picture)) }.lay(&mut part, 2);
        assert_eq!(part, picture);
        // On its edge, and without a picture yet.
        assert_eq!(Lead::of(Turn::new([0.0, 0.0, 0.0, 1.0]), [0.0; 2], [1.0; 2]), Lead::Nowhere);
        let mut part = vec![0; 2 * 2 * 4];
        Under { area: [0; 4], clip: [i64::MIN, i64::MIN, i64::MAX, i64::MAX], lead, picture: Some((0, 0, &[])) }.lay(&mut part, 2);
        assert_eq!(part, [0; 16]);
    }
}
