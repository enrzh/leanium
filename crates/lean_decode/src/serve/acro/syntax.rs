//! The objects of a PDF file: cross-reference tables and streams, object streams, and the
//! values in them. Whatever is not as the standard has it is not read, and nothing is guessed.
//! Then the form is left alone, and the pages are drawn all the same.
//!
//! Every loop ends: each token and each byte that is read counts against a limit, values
//! are nested up to a depth, and only the caller follows references.
use std::collections::{BTreeMap, HashSet};
use std::rc::Rc;

use lean_ipc::media::fields::LENGTH;

pub type Id = (u32, u16);
pub type Dict = BTreeMap<String, Value>;

#[derive(Debug)]
pub enum Value {
    Atom(Vec<u8>),
    Ref(Id),
    Array(Vec<Value>),
    Dict(Dict),
}

impl Value {
    pub fn atom(&self) -> Option<&[u8]> {
        match self {
            Self::Atom(a) => Some(a),
            _ => None,
        }
    }

    pub fn id(&self) -> Option<Id> {
        match self {
            Self::Ref(id) => Some(*id),
            _ => None,
        }
    }

    pub fn dict(&self) -> Option<&Dict> {
        match self {
            Self::Dict(d) => Some(d),
            _ => None,
        }
    }

    pub fn array(&self) -> Option<&[Value]> {
        match self {
            Self::Array(a) => Some(a),
            _ => None,
        }
    }

    pub fn number<T: std::str::FromStr>(&self) -> Option<T> {
        std::str::from_utf8(self.atom()?).ok()?.parse().ok()
    }

    pub fn text(&self) -> Option<String> {
        let a = self.atom()?;
        let mut bytes = Vec::new();
        match a.first()? {
            b'(' => {
                let mut it = a
                    .get(1..a.len().checked_sub(1)?)?
                    .iter()
                    .copied()
                    .peekable();
                while let Some(c) = it.next() {
                    if c != b'\\' {
                        bytes.push(c);
                        continue;
                    }
                    match it.next()? {
                        b'n' => bytes.push(10),
                        b'r' => bytes.push(13),
                        b't' => bytes.push(9),
                        b'\n' => (),
                        b'\r' => {
                            it.next_if_eq(&10);
                        }
                        b @ b'0'..=b'7' => {
                            let mut v = b - 48;
                            for _ in 0..2 {
                                let Some(c) = it.next_if(|c| (48..=55).contains(c)) else {
                                    break;
                                };
                                v = v.wrapping_mul(8).wrapping_add(c - 48);
                            }
                            bytes.push(v);
                        }
                        c => bytes.push(c),
                    }
                }
            }
            b'<' => {
                let mut high = None;
                for &c in a.get(1..a.len().checked_sub(1)?)? {
                    if c.is_ascii_whitespace() {
                        continue;
                    }
                    let n = char::from(c).to_digit(16)? as u8;
                    if let Some(h) = high.take() {
                        bytes.push(h | n)
                    } else {
                        high = Some(n << 4)
                    }
                }
                if let Some(h) = high {
                    bytes.push(h)
                }
            }
            _ => return None,
        }
        let s = if let Some(rest) = bytes.strip_prefix(&[254, 255]) {
            if rest.len() % 2 != 0 {
                return None;
            }
            String::from_utf16(
                &rest
                    .chunks_exact(2)
                    .map(|p| u16::from_be_bytes([p[0], p[1]]))
                    .collect::<Vec<_>>(),
            )
            .ok()?
        } else if let Some(rest) = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]) {
            std::str::from_utf8(rest).ok()?.to_owned()
        } else {
            bytes.into_iter().map(of_pdf_doc).collect()
        };
        (s.encode_utf16().count() <= LENGTH && !s.contains('\0')).then(|| s.replace("\r\n", "\n").replace('\r', "\n"))
    }
}

/// A character of `PDFDocEncoding`.
fn of_pdf_doc(byte: u8) -> char {
    const HIGH: [char; 33] = [
        '•', '†', '‡', '…', '—', '–', 'ƒ', '⁄', '‹', '›', '−', '‰', '„', '“', '”', '‘', '’', '‚', '™', 'ﬁ', 'ﬂ', 'Ł', 'Œ', 'Š',
        'Ÿ', 'Ž', 'ı', 'ł', 'œ', 'š', 'ž', '\u{fffd}', '€',
    ];
    let high = byte.checked_sub(0x80).and_then(|i| HIGH.get(usize::from(i)));
    high.copied().unwrap_or(char::from(byte))
}

/// Longest token: a text of [`LENGTH`] units in hexadecimal digits, or with each byte escaped.
const MAX_TOKEN: usize = 8 * LENGTH + 64;

struct Scan<'a> {
    rest: &'a [u8],
    left: usize,
}

impl<'a> Scan<'a> {
    fn token(&mut self) -> Option<&'a [u8]> {
        self.left = self.left.checked_sub(1)?;
        loop {
            let blank = |c: &u8| *c == 0 || c.is_ascii_whitespace();
            self.rest = self.rest.get(self.rest.iter().take_while(|c| blank(c)).count()..)?;
            if !self.rest.starts_with(b"%") {
                break;
            }
            self.rest = self
                .rest
                .get(self.rest.iter().position(|c| matches!(c, 10 | 13))?..)?;
        }
        let s = self.rest;
        let n = match s.first()? {
            b'<' if s.starts_with(b"<<") => 2,
            b'>' if s.starts_with(b">>") => 2,
            b'<' => s.iter().position(|c| *c == b'>')? + 1,
            b'(' => {
                let (mut depth, mut escape, mut n) = (1, false, 1);
                while depth > 0 {
                    let c = *s.get(n)?;
                    n += 1;
                    if escape {
                        escape = false;
                        continue;
                    }
                    match c {
                        92 => escape = true,
                        40 if depth >= 16 => return None,
                        40 => depth += 1,
                        41 => depth -= 1,
                        _ => (),
                    }
                }
                n
            }
            b'[' | b']' => 1,
            _ => {
                1 + s
                    .get(1..)?
                    .iter()
                    .take_while(|c| **c != 0 && !c.is_ascii_whitespace() && !b"()<>[]/%".contains(c))
                    .count()
            }
        };
        if n > MAX_TOKEN {
            return None;
        }
        self.rest = s.get(n..)?;
        s.get(..n)
    }

    fn num<T: std::str::FromStr>(&mut self) -> Option<T> {
        std::str::from_utf8(self.token()?).ok()?.parse().ok()
    }

    fn value(&mut self, depth: usize) -> Option<Value> {
        if depth > 24 {
            return None;
        }
        let t = self.token()?;
        match t {
            b"<<" => {
                let mut d = Dict::new();
                loop {
                    let key = self.token()?;
                    if key == b">>" {
                        break;
                    }
                    let key = std::str::from_utf8(key.strip_prefix(b"/")?).ok()?;
                    if key.len() > 256
                        || d.len() >= 256
                        || d.insert(key.into(), self.value(depth + 1)?).is_some()
                    {
                        return None;
                    }
                }
                Some(Value::Dict(d))
            }
            b"[" => {
                let mut a = Vec::new();
                loop {
                    let before = self.rest;
                    if self.token()? == b"]" {
                        break;
                    }
                    self.rest = before;
                    if a.len() >= 8192 {
                        return None;
                    }
                    a.push(self.value(depth + 1)?);
                }
                Some(Value::Array(a))
            }
            b"]" | b">>" => None,
            _ => {
                if let Some(id) = std::str::from_utf8(t)
                    .ok()
                    .and_then(|s| s.parse::<u32>().ok())
                {
                    let before = self.rest;
                    if let Some(g) = self.num::<u16>() {
                        if self.token() == Some(b"R") {
                            return Some(Value::Ref((id, g)));
                        }
                    }
                    self.rest = before;
                }
                Some(Value::Atom(t.to_vec()))
            }
        }
    }
}

/// Most entries of all cross-reference sections, and most sections.
const MAX_ENTRIES: usize = 500_000;
const MAX_SECTIONS: usize = 200;
/// So many bytes of objects are read, and so many come out of compressed streams.
const MAX_READ: usize = 16 << 20;
const MAX_INFLATED: usize = 64 << 20;
/// So many objects are read.
const MAX_OBJECTS: usize = 40_000;
/// Longest object, without the bytes of its stream.
const MAX_OBJECT: usize = 256 << 10;

/// Where an object is.
#[derive(Clone, Copy)]
enum At {
    /// So far into the file, with this generation.
    Offset(usize, u16),
    /// In this object stream, as the one of this number.
    Within(u32, usize),
    /// It was deleted.
    Nowhere,
}

/// The objects of an object stream.
struct Pack {
    data: Vec<u8>,
    /// Their numbers, and where they begin.
    all: Vec<(u32, usize)>,
}

#[derive(Clone)]
struct Entry {
    value: Rc<Value>,
    /// Where the bytes of its stream begin in the file, if it is one.
    stream: Option<usize>,
}

pub struct File<'a> {
    data: &'a [u8],
    /// Where the newest cross-reference section is.
    pub prev: usize,
    /// That is a stream, and what comes after it has to be one too.
    pub streamed: bool,
    pub root: Id,
    /// No object has this number or a higher one.
    pub size: u32,
    pub trailer: Value,
    places: BTreeMap<u32, At>,
    cache: BTreeMap<u32, Entry>,
    packs: BTreeMap<u32, Rc<Pack>>,
    budget: usize,
    inflated: usize,
}

/// One object at a place in the file, which has to be this one if one is named.
fn object_at(data: &[u8], at: usize, id: Option<Id>, budget: &mut usize) -> Option<Entry> {
    let tail = data.get(at..)?;
    let part = tail.get(..tail.len().min(MAX_OBJECT).min(*budget))?;
    let mut s = Scan { rest: part, left: 100_000 };
    let found = (s.num::<u32>()?, s.num::<u16>()?);
    if id.is_some_and(|id| id != found) || s.token()? != b"obj" {
        return None;
    }
    let value = Rc::new(s.value(0)?);
    let is_stream = match s.token()? {
        b"endobj" => false,
        b"stream" => true,
        _ => return None,
    };
    let read = part.len() - s.rest.len();
    *budget = budget.checked_sub(read)?;
    let end = match s.rest {
        [b'\r', b'\n', ..] => 2,
        [b'\r' | b'\n', ..] => 1,
        _ => 0,
    };
    Some(Entry { value, stream: is_stream.then_some(at + read + end) })
}

/// What a filter has made of it, if it is one that is known here.
fn unpack(raw: &[u8], d: &Dict, left: &mut usize) -> Option<Vec<u8>> {
    let one = |key: &str| match d.get(key) {
        Some(Value::Array(all)) if all.len() > 1 => None,
        Some(Value::Array(all)) => Some(all.first()),
        other => Some(other),
    };
    let out = match one("Filter")?.map(Value::atom) {
        None => raw.to_vec(),
        Some(Some(b"/FlateDecode")) => miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(raw, *left).ok()?,
        Some(_) => return None,
    };
    *left = left.checked_sub(out.len())?;
    let parms = match one("DecodeParms")? {
        Some(parms) if parms.atom() != Some(b"null") => parms.dict()?,
        _ => return Some(out),
    };
    let number = |key: &str, usual: usize| parms.get(key).map_or(Some(usual), Value::number::<usize>);
    match number("Predictor", 1)? {
        1 => return Some(out),
        10..=15 if number("Colors", 1)? == 1 && number("BitsPerComponent", 8)? == 8 => {}
        _ => return None,
    }
    // The filters of PNG, for one byte a pixel.
    let columns = number("Columns", 1)?;
    if !(1..=65_536).contains(&columns) {
        return None;
    }
    let mut above = vec![0u8; columns];
    let mut flat = Vec::with_capacity(out.len());
    for row in out.chunks_exact(columns + 1) {
        let (kind, row) = row.split_first()?;
        let (mut left, mut corner) = (0u8, 0u8);
        for (byte, up) in row.iter().zip(above.iter_mut()) {
            let guess = match kind {
                0 => 0,
                1 => left,
                2 => *up,
                3 => ((u16::from(left) + u16::from(*up)) / 2) as u8,
                4 => {
                    let (a, b, c) = (i16::from(left), i16::from(*up), i16::from(corner));
                    let (to_a, to_b, to_c) = ((b - c).abs(), (a - c).abs(), (a + b - 2 * c).abs());
                    if to_a <= to_b && to_a <= to_c {
                        left
                    } else if to_b <= to_c {
                        *up
                    } else {
                        corner
                    }
                }
                _ => return None,
            };
            corner = *up;
            left = byte.wrapping_add(guess);
            *up = left;
            flat.push(left);
        }
    }
    Some(flat)
}

impl<'a> File<'a> {
    pub fn open(data: &'a [u8]) -> Option<Self> {
        const START: &[u8] = b"startxref";
        let end = data.get(data.len().saturating_sub(2048)..)?;
        let at = end.windows(START.len()).rposition(|w| w == START)?;
        let prev = Scan { rest: end.get(at + START.len()..)?, left: 9 }.num::<usize>()?;
        let mut file = Self {
            data,
            prev,
            streamed: false,
            root: (0, 0),
            size: 0,
            trailer: Value::Array(Vec::new()),
            places: BTreeMap::new(),
            cache: BTreeMap::new(),
            packs: BTreeMap::new(),
            budget: MAX_READ,
            inflated: MAX_INFLATED,
        };
        let mut entries = MAX_ENTRIES;
        let mut seen = HashSet::new();
        let mut next = Some(prev);
        // The newest section comes first, and what it says counts. The next one can be before or
        // behind it: a file made for the web has its first page's section in front.
        while let Some(at) = next {
            if seen.len() >= MAX_SECTIONS || !seen.insert(at) {
                return None;
            }
            let (trailer, streamed) = file.section(at, &mut entries)?;
            let d = trailer.dict()?;
            if d.contains_key("Encrypt") {
                return None;
            }
            if let Some(more) = d.get("XRefStm").filter(|_| !streamed) {
                file.section(more.number()?, &mut entries)?;
            }
            next = match d.get("Prev") {
                Some(at) => Some(at.number()?),
                None => None,
            };
            if seen.len() == 1 {
                file.root = d.get("Root")?.id()?;
                file.size = d.get("Size")?.number()?;
                (file.trailer, file.streamed) = (trailer, streamed);
            }
        }
        let last = file.places.keys().next_back().copied().unwrap_or(0);
        file.size = file.size.max(last.checked_add(1)?);
        (file.size <= 10_000_000).then_some(file)
    }

    /// Reads a cross-reference section. What is known already stays. Returns its trailer, and
    /// whether it is a stream.
    fn section(&mut self, at: usize, entries: &mut usize) -> Option<(Value, bool)> {
        let tail = self.data.get(at..)?;
        if !tail.trim_ascii_start().starts_with(b"xref") {
            return Some((self.streamed_section(at, entries)?, true));
        }
        let mut s = Scan { rest: tail.get(..tail.len().min(12 << 20))?, left: 3 * MAX_ENTRIES + 100_000 };
        s.token()?;
        loop {
            let t = s.token()?;
            if t == b"trailer" {
                return Some((s.value(0)?, false));
            }
            let first: u32 = std::str::from_utf8(t).ok()?.parse().ok()?;
            let count = s.num::<u32>()?;
            *entries = entries.checked_sub((count as usize).checked_add(1)?)?;
            for id in first..first.checked_add(count)? {
                let (offset, generation) = (s.num::<usize>()?, s.num::<u16>()?);
                let place = match s.token()? {
                    b"n" if offset > 0 => At::Offset(offset, generation),
                    b"n" | b"f" => At::Nowhere,
                    _ => return None,
                };
                self.places.entry(id).or_insert(place);
            }
        }
    }

    fn streamed_section(&mut self, at: usize, entries: &mut usize) -> Option<Value> {
        let Entry { value, stream } = object_at(self.data, at, None, &mut self.budget)?;
        let d = value.dict()?;
        if d.get("Type").and_then(Value::atom) != Some(b"/XRef") {
            return None;
        }
        let from = stream?;
        let length = d.get("Length")?.number::<usize>()?;
        let raw = self.data.get(from..from.checked_add(length)?)?;
        let table = unpack(raw, d, &mut self.inflated)?;
        let numbers = |v: &Value| v.array()?.iter().map(Value::number::<u32>).collect::<Option<Vec<_>>>();
        let widths = numbers(d.get("W")?)?;
        let [a, b, c] = widths.get(..3)? else { return None };
        if [a, b, c].iter().any(|w| **w > 8) || *b == 0 {
            return None;
        }
        let [a, b, c] = [*a as usize, *b as usize, *c as usize];
        let parts = match d.get("Index") {
            Some(v) => numbers(v)?,
            None => vec![0, d.get("Size")?.number()?],
        };
        let mut rows = table.chunks_exact(a + b + c);
        let whole = |bytes: &[u8]| bytes.iter().fold(0u64, |n, byte| n << 8 | u64::from(*byte));
        'all: for part in parts.chunks_exact(2) {
            for id in part[0]..part[0].checked_add(part[1])? {
                // A section can be shorter than it says.
                let Some(row) = rows.next() else { break 'all };
                *entries = entries.checked_sub(1)?;
                let (kind, rest) = row.split_at(a);
                let (first, second) = rest.split_at(b);
                let (first, second) = (whole(first), whole(second));
                let place = match if a == 0 { 1 } else { whole(kind) } {
                    1 => match (usize::try_from(first), u16::try_from(second)) {
                        (Ok(offset), Ok(generation)) => At::Offset(offset, generation),
                        _ => At::Nowhere,
                    },
                    2 => match (u32::try_from(first), usize::try_from(second)) {
                        (Ok(pack), Ok(index)) => At::Within(pack, index),
                        _ => At::Nowhere,
                    },
                    _ => At::Nowhere,
                };
                self.places.entry(id).or_insert(place);
            }
        }
        // Nobody else has it.
        Rc::try_unwrap(value).ok()
    }

    /// An object that is not in an object stream.
    fn plain(&mut self, id: Id) -> Option<Entry> {
        if let Some(entry) = self.cache.get(&id.0) {
            return Some(entry.clone());
        }
        match *self.places.get(&id.0)? {
            At::Offset(at, generation) if generation == id.1 => object_at(self.data, at, Some(id), &mut self.budget),
            _ => None,
        }
    }

    /// The bytes of a stream as they are in the file, and what is said about them.
    pub fn stream(&mut self, id: Id) -> Option<(Rc<Value>, &'a [u8])> {
        let Entry { value, stream } = self.plain(id)?;
        let from = stream?;
        let length = value.dict()?.get("Length")?;
        let length = match length.id() {
            // No stream says how long a stream is, so this goes no deeper.
            Some(id) => self.plain(id)?.value.number::<usize>()?,
            None => length.number()?,
        };
        Some((value, self.data.get(from..from.checked_add(length)?)?))
    }

    fn pack(&mut self, number: u32) -> Option<Rc<Pack>> {
        if let Some(pack) = self.packs.get(&number) {
            return Some(pack.clone());
        }
        let (value, raw) = self.stream((number, 0))?;
        let d = value.dict()?;
        if d.get("Type").and_then(Value::atom) != Some(b"/ObjStm") {
            return None;
        }
        let (count, first) = (d.get("N")?.number::<usize>()?, d.get("First")?.number::<usize>()?);
        let data = unpack(raw, d, &mut self.inflated)?;
        if count > MAX_ENTRIES {
            return None;
        }
        let mut s = Scan { rest: data.get(..first)?, left: 2 * count };
        let mut all = Vec::new();
        for _ in 0..count {
            all.push((s.num()?, first.checked_add(s.num()?)?));
        }
        let pack = Rc::new(Pack { data, all });
        self.packs.insert(number, pack.clone());
        Some(pack)
    }

    fn entry(&mut self, id: Id) -> Option<Entry> {
        if let Some(entry) = self.cache.get(&id.0) {
            return Some(entry.clone());
        }
        if self.cache.len() >= MAX_OBJECTS {
            return None;
        }
        let entry = match *self.places.get(&id.0)? {
            At::Offset(..) => self.plain(id)?,
            At::Within(number, index) if id.1 == 0 => {
                let pack = self.pack(number)?;
                let &(found, at) = pack.all.get(index)?;
                if found != id.0 {
                    return None;
                }
                let tail = pack.data.get(at..)?;
                let part = tail.get(..tail.len().min(MAX_OBJECT).min(self.budget))?;
                let mut s = Scan { rest: part, left: 100_000 };
                let value = Rc::new(s.value(0)?);
                self.budget = self.budget.checked_sub(part.len() - s.rest.len())?;
                Entry { value, stream: None }
            }
            _ => return None,
        };
        self.cache.insert(id.0, entry.clone());
        Some(entry)
    }

    pub fn object(&mut self, id: Id) -> Option<Rc<Value>> {
        Some(self.entry(id)?.value)
    }

    pub fn is_stream(&mut self, id: Id) -> bool {
        self.entry(id).is_some_and(|e| e.stream.is_some())
    }

    pub fn resolve<R>(&mut self, v: &Value, f: impl FnOnce(&Value) -> Option<R>) -> Option<R> {
        match v.id() {
            Some(id) => f(self.object(id)?.as_ref()),
            None => f(v),
        }
    }
}
