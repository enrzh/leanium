//! Strict subset for classic cross-reference tables. No object guessing in
//! streams. Unsupported structures leave the ordinary page reader alone.
use std::collections::{BTreeMap, HashSet};
use std::rc::Rc;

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
        } else {
            bytes.into_iter().map(char::from).collect()
        };
        (s.len() <= 4096 && !s.contains('\0')).then(|| s.replace("\r\n", "\n").replace('\r', "\n"))
    }
}

struct Scan<'a> {
    rest: &'a [u8],
    left: usize,
}

impl<'a> Scan<'a> {
    fn token(&mut self) -> Option<&'a [u8]> {
        self.left = self.left.checked_sub(1)?;
        loop {
            self.rest = self.rest.trim_ascii_start();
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
                    .take_while(|c| !c.is_ascii_whitespace() && !b"()<>[]/%".contains(c))
                    .count()
            }
        };
        if n > 16386 {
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
                        || key.contains('#')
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
                        if self.token()? == b"R" {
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

pub struct File<'a> {
    data: &'a [u8],
    pub prev: usize,
    pub root: Id,
    pub size: u32,
    pub trailer: Value,
    offsets: BTreeMap<Id, usize>,
    cache: BTreeMap<Id, Rc<Value>>,
    budget: usize,
}

impl<'a> File<'a> {
    pub fn open(data: &'a [u8]) -> Option<Self> {
        let end = data.trim_ascii_end().strip_suffix(b"%%EOF")?;
        let at = end.windows(9).rposition(|w| w == b"startxref")?;
        let prev: usize = std::str::from_utf8(end.get(at + 9..)?)
            .ok()?
            .trim()
            .parse()
            .ok()?;
        let mut offsets = BTreeMap::new();
        let mut seen = HashSet::new();
        let mut latest = None;
        let mut pos = prev;
        let mut remaining = 100_000usize;
        for revision in 0..16 {
            let mut s = Scan {
                rest: data.get(pos..)?.get(..(data.len() - pos).min(4 << 20))?,
                left: 400_000,
            };
            if s.token()? != b"xref" {
                return None;
            }
            loop {
                let t = s.token()?;
                if t == b"trailer" {
                    break;
                }
                let first: u32 = std::str::from_utf8(t).ok()?.parse().ok()?;
                let count = s.num::<u32>()?;
                remaining = remaining.checked_sub(count as usize + 1)?;
                for id in first..first.checked_add(count)? {
                    let (offset, g) = (s.num::<usize>()?, s.num::<u16>()?);
                    match s.token()? {
                        b"n" => {
                            if seen.insert(id) {
                                offsets.insert((id, g), offset);
                            }
                        }
                        b"f" => {
                            seen.insert(id);
                        }
                        _ => return None,
                    }
                }
            }
            let trailer = s.value(0)?;
            let d = trailer.dict()?;
            if d.contains_key("Encrypt") || d.contains_key("XRefStm") {
                return None;
            }
            let next = d.get("Prev").map(|v| v.number::<usize>());
            latest.get_or_insert(trailer);
            let Some(next) = next else { break };
            pos = next.filter(|p| *p < pos && revision < 15)?;
        }
        let trailer = latest?;
        let d = trailer.dict()?;
        let size = d.get("Size")?.number::<u32>()?;
        if size > 10_000_000 || seen.iter().any(|id| *id >= size) {
            return None;
        }
        Some(Self {
            data,
            prev,
            size,
            root: d.get("Root")?.id()?,
            trailer,
            offsets,
            cache: BTreeMap::new(),
            budget: 8 << 20,
        })
    }

    pub fn object(&mut self, id: Id) -> Option<Rc<Value>> {
        if let Some(v) = self.cache.get(&id) {
            return Some(v.clone());
        }
        if self.cache.len() >= 12000 {
            return None;
        }
        let tail = self.data.get(*self.offsets.get(&id)?..)?;
        let len = tail.len().min(256 << 10).min(self.budget);
        let mut s = Scan {
            rest: tail.get(..len)?,
            left: 32000,
        };
        if (s.num::<u32>()?, s.num::<u16>()?) != id || s.token()? != b"obj" {
            return None;
        }
        let value = Rc::new(s.value(0)?);
        if !matches!(s.token()?, b"endobj" | b"stream") {
            return None;
        }
        self.budget = self.budget.checked_sub(len - s.rest.len())?;
        self.cache.insert(id, value.clone());
        Some(value)
    }

    pub fn resolve<R>(&mut self, v: &Value, f: impl FnOnce(&Value) -> Option<R>) -> Option<R> {
        match v.id() {
            Some(id) => f(self.object(id)?.as_ref()),
            None => f(v),
        }
    }
}
