//! Names that script looks for: those of a selector and of a live collection.
//!
//! They do not become names of the document, or asking for many would fill it.
//! So one may be unknown to the document until an element has it, and one that
//! no element has any more may be forgotten and come back as another atom. Who
//! keeps a [`Name`] looks it up again before each use; [`Seen`] tells when that
//! can be left out, which is nearly always.

use std::cell::Cell;

use lean_dom::{Atom, Document};

/// A name to compare with those in the document.
#[derive(Debug)]
pub(crate) struct Name {
    text: Box<str>,
    /// The empty atom, which is the name of nothing, if the document does not
    /// know the text.
    atom: Cell<Atom>,
}

impl Name {
    /// One that is still to be looked up.
    pub fn new(text: &str) -> Name {
        Name {
            text: text.into(),
            atom: Cell::new(Atom::EMPTY),
        }
    }

    #[inline]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// For comparing with atoms of the document; [`Atom::EMPTY`] if nothing in
    /// it has this name.
    #[inline]
    pub fn atom(&self) -> Atom {
        self.atom.get()
    }

    #[inline]
    pub fn is(&self, other: Option<Atom>) -> bool {
        let atom = self.atom.get();
        other == Some(atom) && atom != Atom::EMPTY
    }

    fn look_up(&self, doc: &Document) -> bool {
        let found = doc.peek_atom(&self.text);
        self.atom.set(found.unwrap_or(Atom::EMPTY));
        found.is_some()
    }
}

/// What the document knew when some names were looked up.
#[derive(Debug)]
pub(crate) struct Seen {
    sweeps: Cell<u32>,
    /// The size of its names, which grows with each new one, or [`ALL`] if it
    /// knew those that were looked up.
    bytes: Cell<usize>,
}

const ALL: usize = usize::MAX;
const NEVER: usize = usize::MAX - 1;

impl Default for Seen {
    fn default() -> Self {
        Seen {
            sweeps: Cell::new(0),
            bytes: Cell::new(NEVER),
        }
    }
}

impl Seen {
    /// Whether another look would find the same atoms.
    #[inline]
    pub fn is_current(&self, doc: &Document) -> bool {
        let bytes = self.bytes.get();
        self.sweeps.get() == doc.name_sweeps() && (bytes == ALL || bytes == doc.name_bytes())
    }

    /// Looks up the names that `each` goes through.
    pub fn look_up(&self, doc: &Document, each: impl FnOnce(&mut dyn FnMut(&Name))) {
        let mut all = true;
        each(&mut |name| all &= name.look_up(doc));
        self.sweeps.set(doc.name_sweeps());
        self.bytes.set(if all { ALL } else { doc.name_bytes() });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_come_go_and_come_back() {
        let mut doc = Document::new();
        let el = doc.create_element("p");
        let (name, seen) = (Name::new("some-class"), Seen::default());
        let look = |doc: &Document| {
            let again = !seen.is_current(doc);
            if again {
                seen.look_up(doc, |f| f(&name));
            }
            again
        };
        assert!(look(&doc));
        assert!(!look(&doc));
        assert_eq!(name.atom(), Atom::EMPTY);
        assert!(!name.is(Some(Atom::EMPTY)) && !name.is(None));

        doc.set_attr(el, "class", "some-class").unwrap();
        assert!(look(&doc));
        assert!(name.is(doc.classes(el).first().copied()));
        // It is known, so others make no difference.
        doc.set_attr(el, "class", "some-class other-class").unwrap();
        assert!(!look(&doc));

        doc.set_attr(el, "class", "").unwrap();
        doc.set_max_name_bytes(1);
        doc.set_attr(el, "title", "x").unwrap();
        assert_eq!(doc.name_sweeps(), 1);
        assert!(look(&doc));
        assert_eq!(name.atom(), Atom::EMPTY);
        doc.set_attr(el, "class", "some-class").unwrap();
        assert!(look(&doc));
        assert!(name.is(doc.classes(el).first().copied()));
    }
}
