//! Definite-length CTAP CBOR. Only integers and text may be map keys.
//! Build maps in CTAP canonical key order, reject duplicate keys on input.
use super::{Result, DENIED};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Value {
    I(i64),
    B(Vec<u8>),
    T(String),
    A(Vec<Value>),
    M(Vec<(Value, Value)>),
    Bool(bool),
    Null,
}
use Value::*;

pub(super) fn t(s: &str) -> Value {
    T(s.to_owned())
}
pub(super) fn b(s: &[u8]) -> Value {
    B(s.to_vec())
}

fn head(out: &mut Vec<u8>, kind: u8, n: u64) {
    let base = kind << 5;
    let size = match n {
        0..=23 => {
            out.push(base + n as u8);
            return;
        }
        24..=255 => 1usize,
        256..=65535 => 2,
        65536..=4294967295 => 4,
        _ => 8,
    };
    out.push(base + 24 + size.trailing_zeros() as u8);
    out.extend_from_slice(&n.to_be_bytes()[8 - size..]);
}

impl Value {
    pub(super) fn encode(&self, out: &mut Vec<u8>) {
        match self {
            I(n) if *n < 0 => head(out, 1, !*n as u64),
            I(n) => head(out, 0, *n as u64),
            B(v) => {
                head(out, 2, v.len() as u64);
                out.extend(v)
            }
            T(v) => {
                head(out, 3, v.len() as u64);
                out.extend(v.as_bytes())
            }
            A(v) => {
                head(out, 4, v.len() as u64);
                for item in v {
                    item.encode(out)
                }
            }
            M(v) => {
                head(out, 5, v.len() as u64);
                for (k, item) in v {
                    k.encode(out);
                    item.encode(out)
                }
            }
            Bool(v) => out.push(0xf4 + u8::from(*v)),
            Null => out.push(0xf6),
        }
    }

    pub(super) fn get(&self, key: Value) -> Option<&Self> {
        let M(entries) = self else { return None };
        entries.iter().find(|(k, _)| *k == key).map(|p| &p.1)
    }
    pub(super) fn at(&self, key: i64) -> Result<&Self> {
        self.get(I(key)).ok_or(DENIED)
    }
    pub(super) fn bytes(&self) -> Result<&[u8]> {
        if let B(v) = self {
            Ok(v)
        } else {
            Err(DENIED)
        }
    }
    pub(super) fn int(&self) -> Result<i64> {
        if let I(n) = self {
            Ok(*n)
        } else {
            Err(DENIED)
        }
    }
    pub(super) fn read(input: &mut &[u8]) -> Result<Self> {
        if input.len() > 7609 {
            return Err(DENIED);
        }
        parse(input, 0, &mut 1024)
    }
}

fn take<'a>(input: &mut &'a [u8], len: usize) -> Result<&'a [u8]> {
    let (a, b) = input.split_at_checked(len).ok_or(DENIED)?;
    *input = b;
    Ok(a)
}
fn parse(input: &mut &[u8], depth: u8, left: &mut usize) -> Result<Value> {
    if depth > 8 || *left == 0 {
        return Err(DENIED);
    }
    *left -= 1;
    let byte = take(input, 1)?[0];
    let n = match byte & 31 {
        n @ 0..=23 => u64::from(n),
        n @ 24..=27 => take(input, 1 << (n - 24))?
            .iter()
            .fold(0u64, |a, x| (a << 8) | u64::from(*x)),
        _ => return Err(DENIED),
    };
    let number = i64::try_from(n).map_err(|_| DENIED)?;
    let len = usize::try_from(n).map_err(|_| DENIED)?;
    Ok(match byte >> 5 {
        0 => I(number),
        1 => I(!number),
        2 => b(take(input, len)?),
        3 => t(std::str::from_utf8(take(input, len)?).map_err(|_| DENIED)?),
        4 if len <= 256 => A((0..len)
            .map(|_| parse(input, depth + 1, left))
            .collect::<Result<_>>()?),
        5 if len <= 128 => {
            let mut fields = Vec::new();
            for _ in 0..len {
                let key = parse(input, depth + 1, left)?;
                if !matches!(key, I(_) | T(_)) || fields.iter().any(|(k, _)| k == &key) {
                    return Err(DENIED);
                }
                fields.push((key, parse(input, depth + 1, left)?));
            }
            M(fields)
        }
        7 if byte == 0xf4 || byte == 0xf5 => Bool(byte == 0xf5),
        7 if byte == 0xf6 => Null,
        _ => return Err(DENIED),
    })
}

#[test]
fn rfc8949_appendix_a() {
    for v in [
        &[0x38, 0x63][..],
        &[0x19, 3, 232],
        &[0xa2, 0x61, 0x61, 1, 0x61, 0x62, 0x82, 2, 3],
        &[0x44, 1, 2, 3, 4],
    ] {
        let mut out = vec![];
        Value::read(&mut &v[..]).unwrap().encode(&mut out);
        assert_eq!(v, out);
    }
    for bad in [
        &[0xa2, 1, 2, 1, 3][..],
        &[0x81; 20],
        &[0x5b, 255, 255, 255, 255, 255, 255, 255, 255],
        &[0x42, 1],
    ] {
        assert!(Value::read(&mut &bad[..]).is_err());
    }
}
