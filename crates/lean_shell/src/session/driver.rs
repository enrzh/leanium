//! Shows a page to a test that acts as its user.
//!
//! The page runs in a [`PageSession`], as in a window, and what the test wants
//! to do (`test_input.js`) becomes the [`Command`]s that a window would send. It
//! stands for the browser around the page where that has a part in it: it
//! scrolls when the page leaves that to it, and has a history of the entries
//! of the document. It goes to no other page.
//!
//! Pages have no way here: only the session that [`drive`] makes takes such
//! input, and only the document at its top, not those in frames.

use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_net::Client;
use lean_paint::{encode_png, render, Color, Rect};

use super::{Arrived, Cancel, Command, FullscreenAnswer, Key, Mods, MouseKind, Navigation, PageSession, SessionOptions, Update};
use crate::options::Until;

/// A page at rest for this long is finished.
const QUIET: Duration = Duration::from_millis(300);
/// Timers that are due later are not waited for.
const SOON: Duration = Duration::from_millis(500);
const FRAME: Duration = Duration::from_millis(16);
/// Animations that go on for longer after the last input are endless.
const MOVES: Duration = Duration::from_secs(2);

/// What a page has asked for: a number for the answer, the kind, and more.
#[derive(Debug)]
pub(super) struct Input {
    id: u32,
    kind: String,
    values: Vec<String>,
}

impl Input {
    pub fn new(mut values: std::vec::IntoIter<String>) -> Option<Input> {
        let id = values.next()?.parse().ok()?;
        Some(Input { id, kind: values.next()?, values: values.collect() })
    }

    fn number(&self, i: usize) -> f32 {
        self.values.get(i).and_then(|v| v.parse().ok()).filter(|n: &f32| n.is_finite()).unwrap_or(0.0)
    }

    fn command(&self) -> Result<Command, String> {
        let mods = |i: usize| {
            let bits = self.number(i) as u32;
            Mods { shift: bits & 1 != 0, ctrl: bits & 2 != 0, alt: bits & 4 != 0, meta: bits & 8 != 0 }
        };
        let point = (self.number(0), self.number(1));
        let mouse = |kind| Command::Mouse { kind, point, mods: mods(2) };
        Ok(match &*self.kind {
            "move" => mouse(MouseKind::Move),
            "down" => mouse(MouseKind::Down(self.number(3) as u8)),
            "up" => mouse(MouseKind::Up(self.number(3) as u8)),
            "wheel" => Command::Wheel { point, delta: (self.number(3), self.number(4)), mods: mods(2), notched: false },
            "key" => {
                let text = self.values.first().map_or("", String::as_str);
                let key = key_of(text).ok_or_else(|| format!("there is no key for {text:?}"))?;
                Command::Key { key, mods: mods(2), down: self.values.get(1).is_some_and(|d| d == "1"), paste: None }
            }
            kind => return Err(format!("there is no input '{kind}'")),
        })
    }
}

/// The key that WebDriver has this character for.
fn key_of(text: &str) -> Option<Key> {
    let c = text.chars().next()?;
    Some(match c {
        '\u{e003}' => Key::Backspace,
        '\t' | '\u{e004}' => Key::Tab,
        '\n' | '\r' | '\u{e006}' | '\u{e007}' => Key::Enter,
        '\u{e00c}' => Key::Escape,
        '\u{e00d}' => Key::Text(" ".into()),
        '\u{e00e}' => Key::PageUp,
        '\u{e00f}' => Key::PageDown,
        '\u{e010}' => Key::End,
        '\u{e011}' => Key::Home,
        '\u{e012}' => Key::Left,
        '\u{e013}' => Key::Up,
        '\u{e014}' => Key::Right,
        '\u{e015}' => Key::Down,
        '\u{e017}' => Key::Delete,
        '\u{e031}'..='\u{e03c}' => Key::F((u32::from(c) - 0xe030) as u8),
        '\u{e008}' | '\u{e050}' => Key::Shift,
        '\u{e009}' | '\u{e051}' => Key::Control,
        '\u{e00a}' | '\u{e052}' => Key::Alt,
        '\u{e03d}' | '\u{e053}' => Key::Meta,
        '\u{e000}'..='\u{e05d}' => return None,
        _ => Key::Text(text.to_owned()),
    })
}

/// The browser around the page.
struct Around {
    /// The entries of the document in the history, and the current one.
    entries: Vec<(String, u32)>,
    entry: usize,
}

impl Around {
    fn follow(&mut self, s: &mut PageSession, now: Instant) {
        // What it does to the page may have an answer in turn.
        for _ in 0..20 {
            let updates = s.take_updates();
            if updates.is_empty() {
                return;
            }
            for u in updates {
                self.take(s, u, now);
            }
        }
    }

    fn take(&mut self, s: &mut PageSession, update: Update, now: Instant) {
        let scroll = |s: &mut PageSession, x: f32, y: f32| {
            let most = s.limits();
            s.command(Command::Scroll(x.min(most.0).max(0.0), y.min(most.1).max(0.0)), now);
        };
        let (x, y) = s.scroll();
        let page = s.viewport().height * 0.875;
        match update {
            Update::ScrollTo(x, y) => scroll(s, x, y),
            Update::WheelDefault { delta, .. } | Update::WheelBack { turn: 0, delta, .. } => scroll(s, x + delta.0, y + delta.1),
            Update::KeyDefault(key, mods) if !mods.ctrl && !mods.alt && !mods.meta => match key {
                Key::Up => scroll(s, x, y - 40.0),
                Key::Down => scroll(s, x, y + 40.0),
                Key::Left => scroll(s, x - 40.0, y),
                Key::Right => scroll(s, x + 40.0, y),
                Key::PageUp => scroll(s, x, y - page),
                Key::PageDown => scroll(s, x, y + page),
                Key::Text(t) if t == " " => scroll(s, x, if mods.shift { y - page } else { y + page }),
                Key::Home => scroll(s, x, 0.0),
                Key::End => scroll(s, x, f32::MAX),
                _ => {}
            },
            Update::SameDocument { url, state, push } => {
                if push {
                    self.entries.truncate(self.entry + 1);
                    self.entries.push((url, state));
                    self.entry += 1;
                } else {
                    self.entries[self.entry] = (url, state);
                }
            }
            Update::Travel(by) => {
                let to = self.entry as i64 + i64::from(by);
                if let Some((url, state)) = usize::try_from(to).ok().and_then(|i| self.entries.get(i)).cloned() {
                    self.entry = to as usize;
                    s.command(Command::Travel { url, state }, now);
                }
            }
            Update::Fullscreen(Some(ask)) => s.command(Command::Fullscreen(FullscreenAnswer::Granted(ask.number)), now),
            Update::Files { ask, .. } => s.command(Command::Files { ask, paths: Vec::new() }, now),
            Update::Navigate { to, .. } => eprintln!("leanium: note: not followed: {}", to.url),
            Update::Reload(_) => eprintln!("leanium: note: the page is not loaded again"),
            _ => {}
        }
    }
}

/// See [`PageLoader::drive`](crate::PageLoader::drive).
pub(crate) fn drive(client: &Arc<Client>, url: &str, options: SessionOptions) -> Result<Vec<u8>, String> {
    let scripts = options.load.scripts.clone();
    let viewport = options.load.viewport;
    let mut arrived = Arrived::fetch(client, &Navigation { url: url.to_owned(), ..Navigation::default() }, options).map_err(|e| e.to_string())?;
    let picture = {
        let cancel = Cancel::default();
        let mut s = PageSession::make(&mut arrived, None, None, true, &cancel, None).ok_or("the page could not be shown")?;
        s.inputs = Some(Vec::new());
        let end = Instant::now() + scripts.budget;
        let words = match scripts.until {
            Until::Console(text) => Some(text),
            _ => None,
        };
        let waits = words.is_some();
        s.services.borrow_mut().last_words = words;
        if !s.open_now(&cancel) {
            return Err("the page could not be shown".into());
        }
        let s = watch(s, end, waits);
        let (width, height, scale) = (viewport.width, viewport.height, viewport.device_pixel_ratio);
        let (x, y) = s.scroll();
        let picture = s.paint(|layout, fonts, images| {
            let mut list = layout.display_list(fonts, Rect::new(x, y, width, height));
            s.nest_frames(&mut list);
            let px = |css: f32| (css * scale).ceil().clamp(1.0, 8192.0) as u32;
            render(&list, images, fonts, px(width), px(height), scale, Color::WHITE).map(|p| encode_png(&p))
        });
        s.close();
        picture
    };
    for e in arrived.errors().iter().take(20) {
        eprintln!("leanium: warning: {e}");
    }
    picture.ok_or("the page has no layout")?.map_err(|e| format!("rendering failed: {e}"))
}

fn watch(mut s: PageSession<'_>, end: Instant, waits: bool) -> PageSession<'_> {
    let mut around = Around { entries: vec![(s.url().to_owned(), 0)], entry: 0 };
    let (mut quiet, mut acted, mut frame) = (Instant::now(), Instant::now(), Instant::now());
    let mut answer = None;
    loop {
        let now = Instant::now();
        if now >= end || waits && s.services.borrow().last_words.is_none() {
            break;
        }
        if s.wake_at(now).is_some_and(|t| t <= now) {
            s.run(now);
        }
        let moves = s.wants_animation() || s.moves_at().is_some_and(|t| t <= now + SOON);
        let moves = moves && now < acted + MOVES;
        if now >= frame {
            frame = now + FRAME;
            s.animate();
            s.refresh();
            around.follow(&mut s, now);
            // The page has seen the input, and drawn what came of it.
            if let Some((id, error)) = answer.take() {
                s.answer_input(id, error);
            }
        }
        let next = s.inputs.as_mut().filter(|i| answer.is_none() && !i.is_empty()).map(|i| i.remove(0));
        if let Some(input) = next {
            answer = Some((input.id, input.command().map(|c| s.command(c, now)).err()));
            around.follow(&mut s, now);
            acted = now;
        }
        let soon = s.wakes(now).is_some_and(|t| t <= now + SOON);
        if s.is_fetching() || soon || moves || answer.is_some() || s.inputs.as_ref().is_some_and(|i| !i.is_empty()) || waits {
            quiet = now;
        } else if now >= quiet + QUIET {
            break;
        }
        let next = s.wake_at(now).map_or(frame, |t| t.min(frame));
        std::thread::sleep(next.saturating_duration_since(Instant::now()).min(FRAME));
    }
    s.refresh();
    s
}
