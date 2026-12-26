//! What documents, service workers and the browser say to each other
//! ([`ServiceNote`]) as bytes, for `lean_ipc::serve`, and those bytes in pieces.

use lean_ipc::serve::{Piece, MAX_NOTE, MAX_PIECE};
use lean_ipc::wire::{Fault, Reader, Writer};
use lean_js::{ParcelRoom, ServiceNote};

/// Most texts of a note, and most buffers that move with a message.
const MAX_LIST: usize = 100_000;
/// Most bytes of the texts of a note that comes from another process.
const MAX_TEXTS: usize = 4 << 20;

/// Sends bytes in pieces for as long as `send` takes them.
pub(crate) fn in_pieces(bytes: &[u8], mut send: impl FnMut(Piece) -> bool) -> bool {
    if bytes.is_empty() {
        return send(Piece { bytes: Vec::new(), last: true });
    }
    let mut pieces = bytes.chunks(MAX_PIECE).peekable();
    while let Some(piece) = pieces.next() {
        if !send(Piece { bytes: piece.to_vec(), last: pieces.peek().is_none() }) {
            return false;
        }
    }
    true
}

/// Puts the pieces together again.
#[derive(Default)]
pub(crate) struct Coming(Vec<u8>);

impl Coming {
    /// All of it, once the last piece is there.
    pub fn take(&mut self, piece: Piece) -> Result<Option<Vec<u8>>, Fault> {
        if self.0.len() + piece.bytes.len() > MAX_NOTE {
            return Err(Fault::Long("something about service workers"));
        }
        if self.0.is_empty() {
            self.0 = piece.bytes;
        } else {
            self.0.extend_from_slice(&piece.bytes);
        }
        Ok(piece.last.then(|| std::mem::take(&mut self.0)))
    }

    /// Whether something has begun.
    pub fn has_begun(&self) -> bool {
        !self.0.is_empty()
    }
}

pub(crate) fn text(from: &mut Reader<'_>, most: usize) -> Result<String, Fault> {
    from.text(most, "text").map(str::to_owned)
}

pub(crate) fn bytes(from: &mut Reader<'_>) -> Result<Vec<u8>, Fault> {
    from.bytes(MAX_NOTE, "bytes").map(<[u8]>::to_vec)
}

pub(crate) fn write_note(to: &mut Writer, note: ServiceNote) {
    to.text(&note.what);
    to.u32(note.id);
    to.list(&note.texts, |to, t| to.text(t));
    to.option(note.body.as_deref(), Writer::bytes);
    to.option(note.parcel.map(lean_js::Parcel::into_bytes), |to, (data, buffers)| {
        to.bytes(&data);
        to.list(&buffers, |to, b| to.bytes(b));
    });
}

/// `None` for a message that there is no room for: it is lost, as is one that a page
/// sends when too many wait.
pub(crate) fn read_note(from: &mut Reader<'_>, room: &ParcelRoom) -> Result<Option<ServiceNote>, Fault> {
    let (what, id) = (text(from, 32)?, from.u32()?);
    let texts = from.list(MAX_LIST, "texts", |from| text(from, MAX_NOTE))?;
    let body = from.option(bytes)?;
    let moved = from.option(|from| Ok((bytes(from)?, from.list(MAX_LIST, "buffers", bytes)?)))?;
    let note = ServiceNote { body, ..ServiceNote::new(&what, id, texts) };
    Ok(match moved {
        None => Some(note),
        Some((data, buffers)) => room.parcel(data, buffers).map(|parcel| ServiceNote { parcel: Some(parcel), ..note }),
    })
}

/// Whether the browser takes a note of another process: it keeps some of the texts.
pub(crate) fn is_brief(note: &ServiceNote) -> bool {
    note.texts.iter().map(String::len).sum::<usize>() <= MAX_TEXTS
}

/// A note as bytes, `None` if it is longer than the other side takes.
pub(crate) fn pack(note: ServiceNote) -> Option<Vec<u8>> {
    let mut to = Writer::default();
    write_note(&mut to, note);
    Some(to.finish()).filter(|bytes| bytes.len() <= MAX_NOTE)
}

/// Undoes [`pack`].
pub(crate) fn unpack(bytes: &[u8], room: &ParcelRoom) -> Result<Option<ServiceNote>, Fault> {
    let mut from = Reader::new(bytes);
    let note = read_note(&mut from, room)?;
    from.finish()?;
    Ok(note)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_note_comes_as_it_was() {
        let room = ParcelRoom::default();
        let parcel = |n: usize| room.parcel(vec![1; n], vec![vec![2; 5], Vec::new()]);
        let note = ServiceNote { body: Some(vec![9; MAX_PIECE + 1]), parcel: parcel(3), ..ServiceNote::new("post", 7, vec!["\u{e4}".into(), String::new()]) };
        let bytes = pack(note).unwrap();
        let (mut coming, mut whole) = (Coming::default(), None);
        assert!(in_pieces(&bytes, |piece| {
            assert!(whole.is_none());
            whole = coming.take(piece).unwrap();
            true
        }));
        assert!(!coming.has_begun());
        let note = unpack(&whole.unwrap(), &room).unwrap().unwrap();
        assert_eq!((note.what.as_str(), note.id, note.texts.len(), note.body.map(|b| b.len())), ("post", 7, 2, Some(MAX_PIECE + 1)));
        assert_eq!(note.parcel.unwrap().into_bytes(), (vec![1; 3], vec![vec![2; 5], Vec::new()]));
        // What waits has a limit, and room again once it is gone.
        let long = parcel(60 << 20).unwrap();
        assert!(parcel(60 << 20).is_none());
        drop(long);
        assert!(parcel(60 << 20).is_some());
    }

    #[test]
    fn what_is_no_note_is_refused() {
        let room = ParcelRoom::default();
        let bytes = pack(ServiceNote::new("get", 1, vec!["x".into()])).unwrap();
        assert!(unpack(&bytes[..bytes.len() - 1], &room).is_err());
        assert!(unpack(&[bytes.as_slice(), &[0]].concat(), &room).is_err());
        let mut coming = Coming::default();
        let piece = || Piece { bytes: vec![0; MAX_PIECE], last: false };
        assert!((0..=MAX_NOTE / MAX_PIECE).any(|_| coming.take(piece()).is_err()));
    }
}
