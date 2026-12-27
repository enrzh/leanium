//! Drag and drop, on its way between the browser and the pages ([`Drag`], [`Start`]).
//!
//! The browser owns a drag. A page says that one begins and what is in it. From then on the
//! pages only hear where it is, and what kinds of things are dragged. What it is goes only
//! with [`Step::Drop`], and only to the document that it is dropped on.

use crate::act::{cut, MAX_PASTE, MAX_TITLE};
use crate::favor::{area_in, area_out, Area, Picked, MAX_FILES, MAX_NAME};
use crate::wire::{Fault, Reader, Writer};

/// Most kinds of data in one drag.
pub const MAX_ITEMS: usize = 64;
/// Longest name of a kind.
pub const MAX_KIND: usize = 256;
/// Most files and folders in one drag.
pub const MAX_DROPPED: usize = 256;
/// The same with all files that are in the folders, and the bytes of all their names.
pub const MAX_INSIDE: usize = 3000;
pub const MAX_NAMES: usize = 200_000;
/// Most bytes of all data in one drag.
pub const MAX_DATA: usize = MAX_PASTE / 2;
/// Longest message.
pub const MAX: usize = MAX_DATA + MAX_ITEMS * (MAX_KIND + 16) + MAX_DROPPED * (MAX_KIND + 8) + MAX_INSIDE * 48 + MAX_NAMES + MAX_TITLE + 256;

const _: () = assert!(MAX <= MAX_PASTE && MAX_INSIDE <= MAX_FILES && MAX_DROPPED * 512 <= MAX_NAMES);

/// `copy`, one bit of [`Drag::allowed`].
pub const COPY: u8 = 1;
/// `link`
pub const LINK: u8 = 2;
/// `move`
pub const MOVE: u8 = 4;
/// Whatever is allowed was not said by script: `uninitialized`.
pub const UNSAID: u8 = 8;

/// The names of `effectAllowed`, by the bits.
const NAMES: [&str; 8] = ["none", "copy", "link", "copyLink", "move", "copyMove", "linkMove", "all"];

/// The bits of an `effectAllowed` or a `dropEffect`; none for what is neither.
pub fn effects(name: &str) -> u8 {
    match name {
        "uninitialized" => UNSAID | COPY | LINK | MOVE,
        _ => NAMES.iter().position(|n| *n == name).map_or(0, |i| i as u8),
    }
}

/// The name for these bits.
pub fn effects_name(bits: u8) -> &'static str {
    if bits & UNSAID != 0 { "uninitialized" } else { NAMES[usize::from(bits & 7)] }
}

/// What happens to a drag.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Step {
    /// It is over the page: `dragenter` and `dragover`.
    #[default]
    Over,
    /// It is not any more.
    Leave,
    /// The user has let go of it here.
    Drop,
    /// It goes on. For the document where it began: `drag`.
    Going,
    /// It has ended. For the same one: `dragend`.
    End,
}

const STEPS: [Step; 5] = [Step::Over, Step::Leave, Step::Drop, Step::Going, Step::End];

/// A drag, as a page hears of it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Drag {
    /// What has happened.
    pub step: Step,
    /// Where the pointer is, relative to the viewport.
    pub point: (f32, f32),
    /// What may be done, in bits.
    pub allowed: u8,
    /// What was done, at the end.
    pub effect: u8,
    /// Kinds and data. All data is empty before the drop.
    pub items: Vec<(String, String)>,
    /// The types of files. How many there are is no secret.
    pub kinds: Vec<String>,
}

/// A drag that a page begins.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Start {
    /// What may be done, in bits.
    pub allowed: u8,
    /// Kinds and data.
    pub items: Vec<(String, String)>,
    /// What the user sees under the pointer, in words.
    pub label: String,
    /// The picture for it: where the pointer is in that, and how large it is.
    pub image: Option<Area>,
}

/// Keeps no more than fits.
pub fn trim(items: &mut Vec<(String, String)>) {
    let mut room = MAX_DATA;
    items.retain(|(kind, data)| {
        let fits = kind.len() <= MAX_KIND && data.len() <= room;
        if fits {
            room -= data.len();
        }
        fits
    });
    items.truncate(MAX_ITEMS);
}

fn items_out(to: &mut Writer, items: &[(String, String)]) {
    let mut few = items.to_vec();
    trim(&mut few);
    to.list(&few, |to, (kind, data)| {
        to.text(kind);
        to.text(data);
    });
}

fn items_in(from: &mut Reader<'_>) -> Result<Vec<(String, String)>, Fault> {
    let mut room = MAX_DATA;
    from.list(MAX_ITEMS, "dragged", |from| {
        let kind = from.text(MAX_KIND, "kind")?.to_owned();
        let data = from.text(room, "dragged")?.to_owned();
        room -= data.len();
        Ok((kind, data))
    })
}

impl Drag {
    /// The same without what is in it, for all but the drop.
    pub fn hushed(&self) -> Drag {
        let items = self.items.iter().map(|(kind, _)| (kind.clone(), String::new())).collect();
        Drag { items, ..self.clone() }
    }

    pub(crate) fn write(&self, to: &mut Writer) {
        to.u8(STEPS.iter().position(|s| *s == self.step).unwrap_or(0) as u8);
        to.f32(self.point.0);
        to.f32(self.point.1);
        to.u8(self.allowed);
        to.u8(self.effect);
        items_out(to, &self.items);
        to.list(&self.kinds[..self.kinds.len().min(MAX_DROPPED)], |to, kind| to.text(cut(kind, MAX_KIND)));
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<Drag, Fault> {
        Ok(Drag {
            step: *STEPS.get(usize::from(from.u8()?)).ok_or(Fault::Value("drag"))?,
            point: (from.f32()?, from.f32()?),
            allowed: from.u8()?,
            effect: from.u8()?,
            items: items_in(from)?,
            kinds: from.list(MAX_DROPPED, "files", |from| from.text(MAX_KIND, "kind").map(str::to_owned))?,
        })
    }
}

impl Start {
    pub(crate) fn write(&self, to: &mut Writer) {
        to.u8(self.allowed);
        items_out(to, &self.items);
        to.text(cut(&self.label, MAX_TITLE));
        to.option(self.image.as_ref(), area_out);
    }

    pub(crate) fn read(from: &mut Reader<'_>) -> Result<Start, Fault> {
        Ok(Start {
            allowed: from.u8()?,
            items: items_in(from)?,
            label: from.text(MAX_TITLE, "label")?.to_owned(),
            image: from.option(area_in)?,
        })
    }
}

/// How many of the files with names of these lengths can go with one drop.
pub fn room_for(names: impl Iterator<Item = usize>) -> usize {
    let mut room = MAX_NAMES;
    let fits = |length: &usize| room.checked_sub((*length).min(MAX_NAME)).map(|left| room = left).is_some();
    names.take(MAX_INSIDE).take_while(fits).count()
}

pub(crate) fn files_out(to: &mut Writer, files: &[Picked]) {
    to.list(&files[..room_for(files.iter().map(|f| f.name.len()))], |to, f| {
        to.u64(f.number);
        to.text(cut(&f.name, MAX_NAME));
        to.u64(f.size);
        to.option(f.modified, Writer::u64);
    });
}

pub(crate) fn files_in(from: &mut Reader<'_>) -> Result<Vec<Picked>, Fault> {
    let mut room = MAX_NAMES;
    from.list(MAX_INSIDE, "files", |from| {
        let (number, name) = (from.u64()?, from.text(MAX_NAME.min(room), "name")?.to_owned());
        room -= name.len();
        Ok(Picked { number, name, size: from.u64()?, modified: from.option(Reader::u64)? })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effects_have_names() {
        for name in NAMES.iter().chain(&["uninitialized"]) {
            assert_eq!(effects_name(effects(name)), *name);
        }
        assert_eq!((effects("copyLink"), effects("rubbish"), effects_name(255)), (COPY | LINK, 0, "uninitialized"));
    }

    #[test]
    fn what_is_in_folders_has_an_end_too() {
        assert_eq!(room_for(std::iter::repeat_n(3, 10)), 10);
        assert_eq!(room_for(std::iter::repeat_n(3, MAX_INSIDE + 10)), MAX_INSIDE);
        assert_eq!(room_for(std::iter::repeat(1000)), MAX_NAMES / 1000);
        assert_eq!(room_for(std::iter::repeat(usize::MAX)), MAX_NAMES / MAX_NAME);
    }

    #[test]
    fn too_much_is_left_out() {
        let mut items = vec![("a".to_owned(), "x".repeat(MAX_DATA)), ("b".to_owned(), "y".to_owned()), ("c".repeat(MAX_KIND + 1), String::new())];
        trim(&mut items);
        assert_eq!(items.len(), 1);
        let mut many: Vec<_> = (0..100).map(|i| (i.to_string(), String::new())).collect();
        trim(&mut many);
        assert_eq!(many.len(), MAX_ITEMS);
    }
}
