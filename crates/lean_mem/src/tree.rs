//! Freezes trees whose nodes have a name, attributes and text, such as a DOM.
//!
//! The tree is written and read as a series of events in document order. Each
//! kind of data has its own section (structure, names, lengths, text, values),
//! because data of one kind compresses better on its own. Names are stored once.
//!
//! `kind` numbers belong to the caller, for example a namespace for elements
//! and attributes, and text or comment for leaves.

use std::hash::BuildHasher;
use std::io::Write;

use hashbrown::{hash_table::Entry, DefaultHashBuilder, HashTable};

use crate::{MemError, SectionReader, SectionWriter, Snapshot, SnapshotWriter, Tag};

const NAMES: Tag = Tag(*b"TNAM");
const SHAPE: Tag = Tag(*b"TSHP");
const TEXT_LEN: Tag = Tag(*b"TTXL");
const TEXT: Tag = Tag(*b"TTXT");
const VALUE_LEN: Tag = Tag(*b"TVAL");
const VALUE: Tag = Tag(*b"TVAT");
const VERSION: u32 = 1;

// Codes in the shape section. An element is `OPEN + name` followed by its
// attribute names plus one and a 0.
const CLOSE: u64 = 0;
const LEAF: u64 = 1;
const OPEN: u64 = 2;

struct Name {
    kind: u32,
    text: Box<str>,
}

/// Writes one tree into a snapshot, without collecting it first.
pub struct TreeEncoder {
    table: HashTable<u32>,
    names: Vec<Name>,
    hasher: DefaultHashBuilder,
    names_out: SectionWriter,
    shape: SectionWriter,
    text_len: SectionWriter,
    text: SectionWriter,
    value_len: SectionWriter,
    value: SectionWriter,
    depth: usize,
}

impl TreeEncoder {
    /// Opens the sections of a tree. A snapshot can hold one tree.
    pub fn new<W: Write>(w: &mut SnapshotWriter<W>) -> Result<Self, MemError> {
        Ok(TreeEncoder {
            table: HashTable::new(),
            names: Vec::new(),
            hasher: DefaultHashBuilder::default(),
            names_out: w.section(NAMES, VERSION)?,
            shape: w.section(SHAPE, VERSION)?,
            text_len: w.section(TEXT_LEN, VERSION)?,
            text: w.section(TEXT, VERSION)?,
            value_len: w.section(VALUE_LEN, VERSION)?,
            value: w.section(VALUE, VERSION)?,
            depth: 0,
        })
    }

    fn name<W: Write>(
        &mut self,
        w: &mut SnapshotWriter<W>,
        kind: u32,
        text: &str,
    ) -> Result<u64, MemError> {
        let (names, hasher) = (&self.names, &self.hasher);
        let found = self.table.entry(
            hasher.hash_one((kind, text)),
            |&i| names[i as usize].kind == kind && *names[i as usize].text == *text,
            |&i| hasher.hash_one((names[i as usize].kind, &*names[i as usize].text)),
        );
        match found {
            Entry::Occupied(e) => Ok(u64::from(*e.get())),
            Entry::Vacant(e) => {
                let id = names.len() as u32;
                e.insert(id);
                self.names.push(Name {
                    kind,
                    text: text.into(),
                });
                self.names_out.varint(w, u64::from(kind))?;
                self.names_out.str(w, text)?;
                Ok(u64::from(id))
            }
        }
    }

    /// An element with its attributes as `(kind, name, value)`. What follows
    /// until [`close`](Self::close) is inside it.
    pub fn open<'a, W: Write>(
        &mut self,
        w: &mut SnapshotWriter<W>,
        kind: u32,
        name: &str,
        attrs: impl IntoIterator<Item = (u32, &'a str, &'a str)>,
    ) -> Result<(), MemError> {
        let id = self.name(w, kind, name)?;
        self.shape.varint(w, OPEN + id)?;
        for (kind, name, value) in attrs {
            let id = self.name(w, kind, name)?;
            self.shape.varint(w, id + 1)?;
            self.value_len.varint(w, value.len() as u64)?;
            self.value.bytes(w, value.as_bytes())?;
        }
        self.shape.varint(w, 0)?;
        self.depth += 1;
        Ok(())
    }

    /// Ends the current element.
    pub fn close<W: Write>(&mut self, w: &mut SnapshotWriter<W>) -> Result<(), MemError> {
        if self.depth == 0 {
            return Err(MemError::Corrupt("close without open"));
        }
        self.depth -= 1;
        self.shape.varint(w, CLOSE)
    }

    /// A node with text and no children.
    pub fn leaf<W: Write>(
        &mut self,
        w: &mut SnapshotWriter<W>,
        kind: u32,
        text: &str,
    ) -> Result<(), MemError> {
        self.shape.varint(w, LEAF)?;
        self.shape.varint(w, u64::from(kind))?;
        self.text_len.varint(w, text.len() as u64)?;
        self.text.bytes(w, text.as_bytes())
    }

    /// Finishes the sections. All elements must have been closed.
    pub fn finish<W: Write>(self, w: &mut SnapshotWriter<W>) -> Result<(), MemError> {
        if self.depth > 0 {
            return Err(MemError::Corrupt("open without close"));
        }
        for section in [
            self.names_out,
            self.shape,
            self.text_len,
            self.text,
            self.value_len,
            self.value,
        ] {
            section.finish(w)?;
        }
        Ok(())
    }
}

/// Receives the events of [`decode`]. Opens and closes are always balanced.
///
/// `id` numbers the distinct pairs of kind and name from 0 in order of first
/// use, so that a sink can look up its own atom once per name.
pub trait TreeSink {
    /// Start of an element.
    fn open(&mut self, id: u32, kind: u32, name: &str);
    /// An attribute of the element opened last.
    fn attr(&mut self, id: u32, kind: u32, name: &str, value: &str);
    /// A node with text.
    fn leaf(&mut self, kind: u32, text: &str);
    /// End of the current element.
    fn close(&mut self);
}

/// Replays a tree written by [`TreeEncoder`] into `sink`.
///
/// On an error, `sink` has seen a part of the tree.
pub fn decode(snapshot: &Snapshot<'_>, sink: &mut impl TreeSink) -> Result<(), MemError> {
    let open = |tag| {
        let r = snapshot.section(tag)?;
        if r.version() == VERSION {
            Ok(r)
        } else {
            Err(MemError::UnsupportedFormat)
        }
    };
    let mut names = Vec::new();
    let mut r = open(NAMES)?;
    while r.remaining() > 0 {
        names.push(Name {
            kind: r.varint32()?,
            text: r.str()?.into(),
        });
    }
    let name = |i: u64| {
        let at = usize::try_from(i).ok().and_then(|i| names.get(i));
        at.map(|n| (i as u32, n))
            .ok_or(MemError::Corrupt("unknown name"))
    };
    let (mut shape, mut text_len, mut text) = (open(SHAPE)?, open(TEXT_LEN)?, open(TEXT)?);
    let (mut value_len, mut value) = (open(VALUE_LEN)?, open(VALUE)?);
    let mut scratch = Vec::new();
    let mut depth = 0usize;
    while shape.remaining() > 0 {
        match shape.varint()? {
            CLOSE => {
                depth = depth
                    .checked_sub(1)
                    .ok_or(MemError::Corrupt("close without open"))?;
                sink.close();
            }
            LEAF => {
                let kind = shape.varint32()?;
                sink.leaf(kind, next_str(&mut text_len, &mut text, &mut scratch)?);
            }
            code => {
                let (id, n) = name(code - OPEN)?;
                sink.open(id, n.kind, &n.text);
                depth += 1;
                loop {
                    let code = shape.varint()?;
                    if code == 0 {
                        break;
                    }
                    let (id, n) = name(code - 1)?;
                    let v = next_str(&mut value_len, &mut value, &mut scratch)?;
                    sink.attr(id, n.kind, &n.text, v);
                }
            }
        }
    }
    if depth > 0 {
        return Err(MemError::Corrupt("open without close"));
    }
    for r in [text_len, text, value_len, value] {
        r.end()?;
    }
    Ok(())
}

fn next_str<'b>(
    len: &mut SectionReader<'_>,
    data: &mut SectionReader<'_>,
    scratch: &'b mut Vec<u8>,
) -> Result<&'b str, MemError> {
    scratch.clear();
    let n = usize::try_from(len.varint()?).map_err(|_| MemError::Truncated)?;
    data.bytes(n, scratch)?;
    std::str::from_utf8(scratch).map_err(|_| MemError::Corrupt("text is not UTF-8"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Log(String);

    impl TreeSink for Log {
        fn open(&mut self, _: u32, kind: u32, name: &str) {
            self.0 += &format!("<{kind}:{name}>");
        }
        fn attr(&mut self, _: u32, kind: u32, name: &str, value: &str) {
            self.0 += &format!("[{kind}:{name}={value}]");
        }
        fn leaf(&mut self, kind: u32, text: &str) {
            self.0 += &format!("({kind}:{text})");
        }
        fn close(&mut self) {
            self.0 += "/";
        }
    }

    fn write(rows: usize) -> (Vec<u8>, String) {
        let mut w = SnapshotWriter::with_codec(Vec::new(), crate::Codec::Dense, 1024).unwrap();
        let mut t = TreeEncoder::new(&mut w).unwrap();
        let mut log = Log::default();
        t.leaf(&mut w, 9, "").unwrap();
        log.leaf(9, "");
        for i in 0..rows {
            let (v, text) = (format!("/zeile/{i}"), format!("Größe {}", i * 37));
            t.open(&mut w, 0, "li", [(0, "class", "row"), (2, "href", &v)])
                .unwrap();
            log.open(0, 0, "li");
            log.attr(0, 0, "class", "row");
            log.attr(0, 2, "href", &v);
            // Same name, other kind.
            t.open(&mut w, 1, "li", []).unwrap();
            log.open(0, 1, "li");
            t.leaf(&mut w, 3, &text).unwrap();
            log.leaf(3, &text);
            for _ in 0..2 {
                t.close(&mut w).unwrap();
                log.close();
            }
        }
        t.finish(&mut w).unwrap();
        (w.finish().unwrap(), log.0)
    }

    #[test]
    fn round_trip() {
        for rows in [0, 1, 2000] {
            let (data, expected) = write(rows);
            let mut log = Log::default();
            decode(&Snapshot::parse(&data).unwrap(), &mut log).unwrap();
            assert_eq!(log.0, expected);
        }
    }

    #[test]
    fn unbalanced_trees_are_refused() {
        let mut w = SnapshotWriter::new(Vec::new()).unwrap();
        let mut t = TreeEncoder::new(&mut w).unwrap();
        assert!(t.close(&mut w).is_err());
        t.open(&mut w, 0, "p", []).unwrap();
        assert!(t.finish(&mut w).is_err());
    }

    #[test]
    fn wrong_section_contents_are_errors() {
        // Correct containers with random sections: gets past all checksums.
        let mut x = 5u32;
        for _ in 0..3000 {
            let mut w = SnapshotWriter::new(Vec::new()).unwrap();
            for tag in [NAMES, SHAPE, TEXT_LEN, TEXT, VALUE_LEN, VALUE] {
                let mut s = w.section(tag, VERSION).unwrap();
                if tag == NAMES {
                    s.varint(&mut w, 0).unwrap();
                    s.str(&mut w, "a").unwrap();
                }
                for _ in 0..x >> 28 {
                    x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    let small = x >> 16 & 3;
                    let v = if x >> 30 == 0 { x << 3 } else { small };
                    s.varint(&mut w, u64::from(v)).unwrap();
                }
                s.finish(&mut w).unwrap();
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            }
            let data = w.finish().unwrap();
            let _ = decode(&Snapshot::parse(&data).unwrap(), &mut Log::default());
        }
    }
}
