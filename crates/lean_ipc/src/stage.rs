//! What a page plays, for the keys of the keyboard that are for that and the small window
//! of a film ([`Playing`], [`Film`]), and what the user wants of it ([`Do`]).

use crate::act::cut;
use crate::wire::{Fault, Reader, Writer};

/// Longest title, artist and album.
pub const MAX_NAME: usize = 512;
/// The largest picture of the small window, in pixels.
pub const MAX_WIDTH: u32 = 640;
/// See [`MAX_WIDTH`].
pub const MAX_HEIGHT: u32 = 400;
/// The bits of [`Playing::actions`]: the page can go on to the next, and back.
pub const NEXT: u8 = 1;
/// See [`NEXT`].
pub const PREVIOUS: u8 = 2;
/// A player has supplied pictures for this session.
pub const VIDEO: u8 = 4;
/// Listed in the browser, ineligible for system controls.
pub const MENU_ONLY: u8 = 8;

/// What a page plays, or has played and could go on with.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Playing {
    /// Its name, or nothing if the page does not say.
    pub title: String,
    /// Who made it.
    pub artist: String,
    /// What it is on.
    pub album: String,
    /// It plays now.
    pub plays: bool,
    /// Where it is, in seconds.
    pub at: f32,
    /// How long it is; 0 if nobody knows.
    pub long: f32,
    /// What more the page can do.
    pub actions: u8,
}

impl Playing {
    pub(crate) fn write(&self, to: &mut Writer) {
        for name in [&self.title, &self.artist, &self.album] {
            to.text(cut(name, MAX_NAME));
        }
        to.bool(self.plays);
        to.f32(self.at);
        to.f32(self.long);
        to.u8(self.actions);
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<Playing, Fault> {
        let mut name = || from.text(MAX_NAME, "name").map(str::to_owned);
        let (title, artist, album) = (name()?, name()?, name()?);
        let playing = Playing { title, artist, album, plays: from.bool()?, at: from.f32()?, long: from.f32()?, actions: from.u8()? };
        let sound = playing.at >= 0.0 && playing.long >= 0.0 && playing.actions <= NEXT | PREVIOUS | VIDEO | MENU_ONLY;
        sound.then_some(playing).ok_or(Fault::Value("what plays"))
    }
}

/// A picture of a film, small: opaque RGBA rows from the top.
#[derive(Clone, PartialEq)]
pub struct Film {
    /// At most [`MAX_WIDTH`].
    pub width: u32,
    /// At most [`MAX_HEIGHT`].
    pub height: u32,
    /// Four bytes for each.
    pub pixels: Vec<u8>,
}

impl std::fmt::Debug for Film {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Film({}x{})", self.width, self.height)
    }
}

impl Film {
    /// Whether it has as many bytes as it says, and not too many.
    pub fn is_sound(&self) -> bool {
        (1..=MAX_WIDTH).contains(&self.width) && (1..=MAX_HEIGHT).contains(&self.height) && self.pixels.len() == self.width as usize * self.height as usize * 4
    }

    pub(crate) fn write(&self, to: &mut Writer) {
        to.u32(self.width);
        to.u32(self.height);
        to.bytes(&self.pixels);
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<Film, Fault> {
        const MOST: usize = (MAX_WIDTH * MAX_HEIGHT * 4) as usize;
        let film = Film { width: from.u32()?, height: from.u32()?, pixels: from.bytes(MOST, "picture")?.to_vec() };
        film.is_sound().then_some(film).ok_or(Fault::Value("picture"))
    }
}

/// What the user wants of what plays.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Do {
    /// Go on.
    Play,
    /// Stop for now.
    Pause,
    /// The one or the other, by what it does.
    Toggle,
    /// Open the current film in picture-in-picture.
    Picture(u32),
    /// The next one.
    Next,
    /// The one before.
    Previous,
    /// Go to this second.
    Seek(f32),
    /// Nothing: the small window has shown the last picture, and takes another one.
    Shown,
}

impl Do {
    pub(crate) fn write(self, to: &mut Writer) {
        let (what, seconds) = match self {
            Do::Play => (0, None),
            Do::Pause => (1, None),
            Do::Next => (2, None),
            Do::Previous => (3, None),
            Do::Seek(at) => (4, Some(at)),
            Do::Shown => (5, None),
            Do::Toggle => (6, None),
            Do::Picture(ticket) => {
                to.u8(7);
                to.u32(ticket);
                return;
            }
        };
        to.u8(what);
        if let Some(seconds) = seconds {
            to.f32(seconds);
        }
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<Do, Fault> {
        Ok(match from.u8()? {
            0 => Do::Play,
            1 => Do::Pause,
            2 => Do::Next,
            3 => Do::Previous,
            4 => Do::Seek(from.f32()?),
            5 => Do::Shown,
            6 => Do::Toggle,
            7 => Do::Picture(from.u32()?),
            _ => return Err(Fault::Value("what to do with what plays")),
        })
    }
}
