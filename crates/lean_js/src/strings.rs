//! Moving strings between V8 and the document without needless copies.

use lean_dom::{Atom, Document, NodeId};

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
/// Longer attribute values are not worth keeping alive in the cache.
const MAX_CACHED_VALUE: usize = 128;
/// Bound for the tag name table; pages use a few dozen names.
const MAX_TAGS: usize = 1024;

/// An attribute value script has read: its hash and, from the second time on,
/// its V8 string. Values that are read once cost no handle.
#[derive(Default)]
struct ValueEntry {
    hash: u64,
    value: Option<(Box<str>, v8::Global<v8::String>)>,
}

/// Hash of a short string, eight bytes at a time.
#[inline]
fn hash(s: &str) -> u64 {
    const K: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut h = s.len() as u64;
    for chunk in s.as_bytes().chunks(8) {
        let mut word = [0; 8];
        word[..chunk.len()].copy_from_slice(chunk);
        h = (h ^ u64::from_le_bytes(word))
            .wrapping_mul(K)
            .rotate_left(29);
    }
    h.wrapping_mul(K)
}

/// Caches that let repeated DOM calls skip hashing, copying and allocation.
/// All are bounded and only hold strings.
pub(crate) struct StringCaches {
    /// Name string -> atom, indexed by V8's string hash.
    names: Vec<Option<(v8::Global<v8::String>, Atom)>>,
    /// Attribute values by content, so that no DOM change invalidates them.
    values: Vec<ValueEntry>,
    /// Atom -> `tagName` spelling.
    tags: crate::fastmap::FastMap<Atom, v8::Global<v8::String>>,
}

impl StringCaches {
    pub fn new() -> Self {
        StringCaches {
            names: std::iter::repeat_with(|| None).take(NAME_SLOTS).collect(),
            values: std::iter::repeat_with(ValueEntry::default)
                .take(VALUE_SLOTS)
                .collect(),
            tags: Default::default(),
        }
    }

    pub fn clear(&mut self) {
        *self = Self::new();
    }

    /// The atom for a name given by script, ASCII-lowercased if `lower`.
    /// With `create` unset, `None` means the document does not know the name.
    #[inline]
    pub fn atom(
        &mut self,
        scope: &mut v8::Isolate,
        doc: &mut Document,
        name: v8::Local<v8::String>,
        lower: bool,
        create: bool,
    ) -> Option<Atom> {
        let key: v8::Local<v8::Name> = name.into();
        let slot = key.get_identity_hash().get() as u32 as usize % NAME_SLOTS;
        if let Some((cached, atom)) = &self.names[slot] {
            if name == *cached {
                return Some(*atom);
            }
        }
        let cached_atom = self.names[slot].as_ref().map(|(_, atom)| *atom);
        let (atom, cacheable) = with_str(scope, name, |s| {
            // The same name as a different string object, such as one made
            // by concatenation: the slot's atom answers without hashing.
            if let Some(known) = cached_atom {
                if doc.atom_str(known) == s {
                    return (Some(known), false);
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
            let atom = if create {
                Some(doc.intern(s))
            } else {
                doc.atom(s)
            };
            // Names with capitals mean different atoms with and without
            // `lower`, so they stay out of the cache.
            (atom, !upper && s.len() <= MAX_CACHED_VALUE)
        });
        let atom = atom?;
        if cacheable {
            self.names[slot] = Some((v8::Global::new(scope, name), atom));
        }
        Some(atom)
    }

    /// The value of an attribute as a V8 string.
    #[inline]
    pub fn attr_value<'s>(
        &mut self,
        scope: &v8::PinScope<'s, '_, ()>,
        doc: &Document,
        node: NodeId,
        name: Atom,
    ) -> Option<v8::Local<'s, v8::String>> {
        let text = doc.attr(node, name)?;
        if text.len() > MAX_CACHED_VALUE {
            return Some(js_str(scope, text));
        }
        let hash = hash(text);
        let entry = &mut self.values[(hash >> 32) as usize % VALUE_SLOTS];
        if entry.hash != hash {
            *entry = ValueEntry { hash, value: None };
            return Some(js_str(scope, text));
        }
        match &entry.value {
            Some((known, value)) if **known == *text => Some(v8::Local::new(scope, value)),
            _ => {
                let made = js_str(scope, text);
                entry.value = Some((text.into(), v8::Global::new(scope, made)));
                Some(made)
            }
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
            return Some(v8::Local::new(scope, cached));
        }
        let made = js_name(scope, &doc.atom_str(tag).to_ascii_uppercase());
        if self.tags.len() < MAX_TAGS {
            self.tags.insert(tag, v8::Global::new(scope, made));
        }
        Some(made)
    }
}
