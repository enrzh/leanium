//! Moving strings between V8 and the document without needless copies.

use lean_dom::{Atom, Document, NodeId};

use crate::ffi::{self, Quick, Slot, Word};

/// Creates a V8 string. ASCII becomes a one-byte string.
pub(crate) fn js_str<'s>(scope: &v8::PinScope<'s, '_, ()>, s: &str) -> v8::Local<'s, v8::String> {
    let made = if s.is_ascii() {
        v8::String::new_from_one_byte(scope, s.as_bytes(), v8::NewStringType::Normal)
    } else {
        v8::String::new_from_utf8(scope, s.as_bytes(), v8::NewStringType::Normal)
    };
    // Only fails above V8's maximum string length (512 MB).
    made.unwrap_or_else(|| v8::String::empty(scope))
}

/// Creates or finds the unique V8 string with this content. For names.
pub(crate) fn js_name<'s>(scope: &v8::PinScope<'s, '_, ()>, s: &str) -> v8::Local<'s, v8::String> {
    v8::String::new_from_utf8(scope, s.as_bytes(), v8::NewStringType::Internalized)
        .unwrap_or_else(|| v8::String::empty(scope))
}

/// Runs `f` on the string's contents: borrowed from the V8 heap if ASCII,
/// transcoded otherwise. `f` must not touch V8, which its arguments ensure.
#[inline]
pub(crate) fn with_str<R>(
    isolate: &mut v8::Isolate,
    s: v8::Local<v8::String>,
    f: impl FnOnce(&str) -> R,
) -> R {
    let view = v8::ValueView::new(isolate, s);
    match view.as_str() {
        Some(s) => f(s),
        None => f(&view.to_cow_lossy()),
    }
}

/// Capture only inputs that cannot round-trip through Rust strings.
pub(crate) fn lone_units(isolate: &mut v8::Isolate, s: v8::Local<v8::String>) -> Option<Vec<u16>> {
    let view = v8::ValueView::new(isolate, s);
    let v8::ValueViewData::TwoByte(units) = view.data() else { return None };
    char::decode_utf16(units.iter().copied()).any(|c| c.is_err()).then(|| units.to_vec())
}

pub(crate) fn js_units<'s>(scope: &v8::PinScope<'s, '_, ()>, units: &[u16]) -> v8::Local<'s, v8::String> {
    v8::String::new_from_two_byte(scope, units, v8::NewStringType::Normal)
        .unwrap_or_else(|| v8::String::empty(scope))
}

/// Strings up to this length are never too long, which saves the look at the
/// limit.
const SHORT: usize = 1 << 10;

/// `ToString(value)`; `None` if that threw, or if the string is longer than
/// script may hand over.
#[inline]
pub(crate) fn to_js_string<'s>(
    scope: &v8::PinScope<'s, '_>,
    value: v8::Local<'s, v8::Value>,
) -> Option<v8::Local<'s, v8::String>> {
    let s = match v8::Local::<v8::String>::try_from(value) {
        Ok(s) => s,
        Err(_) => value.to_string(scope)?,
    };
    if s.length() > SHORT && s.length() > crate::ffi::shared(scope).limits.string {
        let message = js_str(scope, "the string is too long");
        let error = v8::Exception::range_error(scope, message);
        scope.throw_exception(error);
        return None;
    }
    Some(s)
}

/// [`to_js_string`], copied out of the heap. Lone surrogates become U+FFFD.
pub(crate) fn to_text(scope: &v8::PinScope, value: v8::Local<v8::Value>) -> Option<String> {
    let s = to_js_string(scope, value)?;
    Some(s.to_rust_string_lossy(scope))
}

const NAME_SLOTS: usize = 512;
const VALUE_SLOTS: usize = 512;
pub(crate) const VALID_NAMES: usize = 64;
/// Longer attribute values are not worth keeping alive in the cache.
const MAX_CACHED_VALUE: usize = 128;
/// Bound for the tag name table; pages use a few dozen names.
const MAX_TAGS: usize = 1024;
/// Names that script asks for and the document does not know are interned up to
/// this number, so that asking again is a cache hit.
const MAX_ABSENT: u16 = 1024;
const MAX_ABSENT_LEN: usize = 64;

/// The bytes of a string for comparing and hashing: up to 16 bytes this is the
/// whole contents, beyond that a hash.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Digest {
    len: u32,
    a: u64,
    b: u64,
}

const MIX: u64 = 0x9E37_79B9_7F4A_7C15;

impl Digest {
    const EXACT: usize = 16;

    #[inline(always)]
    fn new(s: &str) -> Digest {
        let s = s.as_bytes();
        let len = s.len() as u32;
        // Overlapping reads instead of a loop over single bytes.
        let (a, b) = if let (Some(a), Some(b)) = (s.first_chunk::<8>(), s.last_chunk::<8>()) {
            if s.len() > Digest::EXACT {
                return Digest::long(s);
            }
            (u64::from_le_bytes(*a), u64::from_le_bytes(*b))
        } else if let (Some(a), Some(b)) = (s.first_chunk::<4>(), s.last_chunk::<4>()) {
            (
                u64::from(u32::from_le_bytes(*a)),
                u64::from(u32::from_le_bytes(*b)),
            )
        } else if let [first, .., last] = *s {
            (u64::from(first) | u64::from(s[1]) << 8, u64::from(last))
        } else {
            (s.first().map_or(0, |&b| u64::from(b)), 0)
        };
        Digest { len, a, b }
    }

    fn long(s: &[u8]) -> Digest {
        let (mut a, mut b) = (s.len() as u64, 0u64);
        let mut words = s.chunks_exact(8);
        for w in &mut words {
            let w = w.first_chunk().map_or(0, |w| u64::from_le_bytes(*w));
            a = (a ^ w).wrapping_mul(MIX).rotate_left(29);
            b = b.rotate_left(5) ^ w;
        }
        let last = s.last_chunk().map_or(0, |w| u64::from_le_bytes(*w));
        a = (a ^ last).wrapping_mul(MIX);
        Digest {
            len: s.len() as u32,
            a,
            b: b ^ last,
        }
    }

    #[inline(always)]
    fn slot(self) -> usize {
        let h = (self.a ^ self.b.rotate_left(32) ^ u64::from(self.len)).wrapping_mul(MIX);
        (h >> 32) as usize % VALUE_SLOTS
    }
}

/// An attribute value or text script has read, and, from the second time on,
/// its V8 string. Values that are read once cost no handle.
#[derive(Default)]
struct ValueEntry {
    digest: Digest,
    value: Option<Slot<v8::String>>,
    /// The contents, if the digest does not hold them.
    text: Option<Box<str>>,
}

impl ValueEntry {
    /// The string for a text with the digest of this entry.
    #[inline(always)]
    fn get(&self, text: &str) -> Option<&Slot<v8::String>> {
        let value = self.value.as_ref()?;
        (text.len() <= Digest::EXACT || self.text.as_deref() == Some(text)).then_some(value)
    }
}

/// An entry of [`StringCaches::names`].
struct KnownName {
    string: Slot<v8::String>,
    atom: Atom,
    /// Counts other string objects with the same contents.
    others: u8,
    /// Whether the document keeps the atom for good. If not, it is good until
    /// names are forgotten, and not for a new attribute or element.
    kept: bool,
}

/// Caches that let repeated DOM calls skip hashing, copying and allocation.
/// All are bounded and only hold strings.
pub(crate) struct StringCaches {
    /// Name string -> atom, indexed by V8's string hash.
    names: Vec<Option<KnownName>>,
    /// How often the document had forgotten names when `names` was looked over.
    sweeps: u32,
    /// The address of a name string -> its slot in `names`. Only a hint: the
    /// garbage collector moves strings, so the slot has to be compared.
    known: Vec<u16>,
    /// Attribute values by content, so that no DOM change invalidates them.
    values: Vec<ValueEntry>,
    /// Atom -> `tagName` spelling.
    tags: crate::fastmap::FastMap<Atom, Slot<v8::String>>,
    /// Number of names interned because of [`MAX_ABSENT`].
    absent: u16,
    /// Whether the last `textContent` that script set was there already.
    pub same_text: bool,
    /// The same of `setAttribute`.
    pub same_attribute: bool,
    /// Some atoms that are valid names of attributes; the empty one is not.
    pub valid_names: [Atom; VALID_NAMES],
}

#[inline(always)]
fn known_slot(address: usize) -> usize {
    (address >> 3 ^ address >> 11) % 256
}

impl StringCaches {
    pub fn new() -> Self {
        StringCaches {
            names: Vec::new(),
            sweeps: 0,
            known: Vec::new(),
            values: Vec::new(),
            tags: Default::default(),
            absent: 0,
            same_text: false,
            same_attribute: false,
            valid_names: [Atom::EMPTY; VALID_NAMES],
        }
    }

    pub fn clear(&mut self, isolate: &mut v8::Isolate) {
        let old = std::mem::replace(self, Self::new());
        let names = old.names.into_iter().flatten().map(|name| name.string);
        let values = old.values.into_iter().filter_map(|v| v.value);
        for slot in names.chain(values).chain(old.tags.into_values()) {
            slot.release(isolate);
        }
    }

    /// The atom of a string object that [`StringCaches::atom`] has seen. It
    /// has no capitals.
    #[inline(always)]
    pub fn known_atom<'q>(&self, q: &Quick<'q>, doc: &Document, name: Word<'q>) -> Option<Atom> {
        let at = *self.known.get(known_slot(name.address()))? as usize;
        let known = self.names[at % NAME_SLOTS].as_ref()?;
        (known.string.word(q) == name && self.sweeps == doc.name_sweeps()).then_some(known.atom)
    }

    /// The document has forgotten names.
    #[cold]
    fn look_over(&mut self, isolate: &mut v8::Isolate, sweeps: u32) {
        self.sweeps = sweeps;
        for entry in &mut self.names {
            if let Some(old) = entry.take_if(|name| !name.kept) {
                old.string.release(isolate);
            }
        }
    }

    /// The V8 string for a text, if there is one.
    #[inline(always)]
    pub fn known_value(&self, text: &str) -> Option<&Slot<v8::String>> {
        if text.len() > MAX_CACHED_VALUE {
            return None;
        }
        self.known_value_at(Digest::new(text), text)
    }

    #[inline(always)]
    fn known_value_at(&self, digest: Digest, text: &str) -> Option<&Slot<v8::String>> {
        let entry = self.values.get(digest.slot())?;
        if entry.digest != digest {
            return None;
        }
        entry.get(text)
    }

    /// [`StringCaches::tag_name`], if it has been asked for before.
    #[inline(always)]
    pub fn known_tag(&self, tag: Atom) -> Option<&Slot<v8::String>> {
        self.tags.get(&tag)
    }

    /// The atom for a name given by script, ASCII-lowercased if `lower`.
    /// With `create` unset, `None` means the document does not know the name, and
    /// the atom is only for use before the next change.
    #[inline]
    pub fn atom(
        &mut self,
        scope: &mut v8::Isolate,
        doc: &mut Document,
        name: v8::Local<v8::String>,
        lower: bool,
        create: bool,
    ) -> Option<Atom> {
        if self.names.is_empty() {
            self.names.resize_with(NAME_SLOTS, || None);
            self.known.resize(256, 0);
        }
        let key: v8::Local<v8::Name> = name.into();
        let slot = key.get_identity_hash().get() as u32 as usize % NAME_SLOTS;
        if self.sweeps != doc.name_sweeps() {
            self.look_over(scope, doc.name_sweeps());
        }
        if let Some(known) = &self.names[slot] {
            if known.string.is(name) && (known.kept || !create) {
                self.known[known_slot(ffi::address(name))] = slot as u16;
                return Some(known.atom);
            }
        }
        let mut entry = self.names[slot].as_mut().filter(|known| known.kept || !create);
        let absent = &mut self.absent;
        let (atom, kept, cacheable) = with_str(scope, name, |s| {
            // The same name as a different string object, such as one made
            // by concatenation: the slot's atom answers without hashing. If
            // that happens often, this object may be the one that is in use.
            if let Some(known) = &mut entry {
                if doc.atom_str(known.atom) == s {
                    known.others = known.others.wrapping_add(1) % 16;
                    return (Some(known.atom), known.kept, known.others == 0);
                }
            }
            let upper = s.bytes().any(|b| b.is_ascii_uppercase());
            let folded;
            let s = if upper && lower {
                folded = s.to_ascii_lowercase();
                &folded
            } else {
                s
            };
            let mut kept = create;
            let mut atom = if create {
                Some(doc.intern(s))
            } else {
                doc.peek_atom(s)
            };
            if atom.is_none() && *absent < MAX_ABSENT && s.len() <= MAX_ABSENT_LEN {
                *absent += 1;
                atom = Some(doc.intern(s));
                kept = true;
            }
            // Names with capitals mean different atoms with and without
            // `lower`, so they stay out of the cache.
            (atom, kept, !upper && s.len() <= MAX_CACHED_VALUE)
        });
        let atom = atom?;
        if cacheable {
            self.known[known_slot(ffi::address(name))] = slot as u16;
            let new = KnownName {
                string: Slot::new(scope, name),
                atom,
                others: 0,
                kept,
            };
            if let Some(old) = self.names[slot].replace(new) {
                old.string.release(scope);
            }
        }
        Some(atom)
    }

    /// The value of an attribute as a V8 string.
    #[inline]
    pub fn attr_value<'s>(
        &mut self,
        scope: &mut v8::PinScope<'s, '_>,
        doc: &Document,
        node: NodeId,
        name: Atom,
    ) -> Option<v8::Local<'s, v8::String>> {
        if name == lean_dom::atoms::ID {
            if let Some(raw) = doc.raw_id(node) {
                return Some(js_units(scope, raw));
            }
        }
        doc.attr(node, name).map(|text| self.value(scope, text))
    }

    /// A text as a V8 string: one that exists already if it is short and was
    /// asked for before.
    pub fn value<'s>(
        &mut self,
        scope: &mut v8::PinScope<'s, '_>,
        text: &str,
    ) -> v8::Local<'s, v8::String> {
        if text.len() > MAX_CACHED_VALUE {
            return js_str(scope, text);
        }
        let digest = Digest::new(text);
        if let Some(value) = self.known_value_at(digest, text) {
            return value.local(scope);
        }
        let made = js_str(scope, text);
        self.replace(scope, digest, text, made);
        made
    }

    /// Remembers the string that script gave for a text, so that the quick path
    /// knows it the next time.
    pub fn keep(&mut self, scope: &mut v8::Isolate, text: &str, given: v8::Local<v8::String>) {
        if text.len() > MAX_CACHED_VALUE {
            return;
        }
        let digest = Digest::new(text);
        if !self
            .known_value_at(digest, text)
            .is_some_and(|v| v.is(given))
        {
            self.replace(scope, digest, text, given);
        }
    }

    /// Keeps the string of a text that was asked for before.
    fn replace(
        &mut self,
        scope: &mut v8::Isolate,
        digest: Digest,
        text: &str,
        made: v8::Local<v8::String>,
    ) {
        if self.values.is_empty() {
            self.values.resize_with(VALUE_SLOTS, ValueEntry::default);
        }
        let entry = &mut self.values[digest.slot()];
        let again = entry.digest == digest;
        let new = ValueEntry {
            digest,
            value: again.then(|| Slot::new(scope, made)),
            text: (again && text.len() > Digest::EXACT).then(|| text.into()),
        };
        if let Some(old) = std::mem::replace(entry, new).value {
            old.release(scope);
        }
    }

    /// `tagName`: uppercase for HTML elements.
    pub fn tag_name<'s>(
        &mut self,
        scope: &v8::PinScope<'s, '_, ()>,
        doc: &Document,
        node: NodeId,
    ) -> Option<v8::Local<'s, v8::String>> {
        let tag = doc.tag(node)?;
        if !doc.is_html_element(node) {
            return Some(js_str(scope, doc.atom_str(tag)));
        }
        if let Some(cached) = self.tags.get(&tag) {
            return Some(cached.local(scope));
        }
        let made = js_name(scope, &doc.atom_str(tag).to_ascii_uppercase());
        if self.tags.len() < MAX_TAGS {
            self.tags.insert(tag, Slot::new(scope, made));
        }
        Some(made)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_string_caches_need_no_slot_arrays() {
        let caches = StringCaches::new();
        assert!(caches.known_value("unread").is_none());
        assert_eq!(
            caches.names.capacity() + caches.values.capacity() + caches.known.capacity(),
            0
        );
    }

    #[test]
    fn digests_of_short_strings_are_exact() {
        let all = [
            "",
            "a",
            "b",
            "aa",
            "ab",
            "ba",
            "aba",
            "abba",
            "abca",
            "abcdabcd",
            "abcdxabcd",
            "0123456789abcdef",
        ];
        for (i, a) in all.iter().enumerate() {
            for (j, b) in all.iter().enumerate() {
                assert_eq!(Digest::new(a) == Digest::new(b), i == j, "{a:?} {b:?}");
            }
        }
        // Three bytes: first, second, last.
        assert!(Digest::new("abc") != Digest::new("acc"));
        assert!(Digest::new("a\0") != Digest::new("a"));
    }
}
