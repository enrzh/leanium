//! Append a revision. The decoder returns only the suffix. Offsets count
//! from the start of the immutable original, even after earlier revisions.
use super::{Form, Id, Kind, Value, Widget};
use lean_ipc::media::fields::REVISION;
use std::collections::BTreeMap;
use std::fmt::Write;

type Changes = BTreeMap<&'static str, String>;

fn emit(v: &Value, out: &mut Vec<u8>) -> Option<()> {
    match v {
        Value::Ref((n, g)) => out.extend(format!("{n} {g} R").bytes()),
        Value::Array(a) => {
            out.push(b'[');
            for item in a {
                emit(item, out)?;
                out.push(b' ');
            }
            out.push(b']');
        }
        Value::Dict(_) => dictionary(v, &Changes::new(), out)?,
        Value::Atom(a) => {
            // Never copy an unrecognized operator into a rewritten object.
            if !matches!(a.first(), Some(b'/' | b'(' | b'<'))
                && !matches!(a.as_slice(), b"true" | b"false" | b"null")
                && !a.iter().all(|c| c.is_ascii_digit() || b"+-.".contains(c))
            {
                return None;
            }
            out.extend_from_slice(a);
        }
    }
    (out.len() < REVISION).then_some(())
}

fn dictionary(v: &Value, patch: &Changes, out: &mut Vec<u8>) -> Option<()> {
    out.extend_from_slice(b"<<");
    for (k, item) in v.dict()? {
        if !patch.contains_key(k.as_str()) {
            out.extend(format!(" /{k} ").bytes());
            emit(item, out)?;
        }
    }
    for (k, value) in patch {
        if !value.is_empty() {
            out.extend(format!(" /{k} {value}").bytes());
        }
    }
    out.extend_from_slice(b" >>");
    Some(())
}

fn unicode(text: &str) -> String {
    let mut s = String::from("<FEFF");
    for c in text.encode_utf16() {
        let _ = write!(s, "{c:04X}");
    }
    s.push('>');
    s
}

// Simple, self-contained normal appearances. Values use UTF-16BE regardless
// of the smaller repertoire of the built-in appearance font.
fn appearance(widget: &Widget, text: &str) -> Option<String> {
    let (w, h) = widget.size;
    if !(0.01..=200000.0).contains(&w) || !(0.01..=200000.0).contains(&h) {
        return None;
    }
    let mut stream = format!("q 1 g 0 0 {w:.4} {h:.4} re f 0 G 0 g 0 0 {w:.4} {h:.4} re S\n");
    if matches!(widget.field.kind, Kind::Check | Kind::Radio) {
        if text == "1" {
            let _ = writeln!(
                stream,
                "1.5 w 0 0 m {w:.4} {h:.4} l 0 {h:.4} m {w:.4} 0 l S"
            );
        }
    } else {
        let comb = widget.field.kind == Kind::Comb;
        let lines = widget.field.kind == Kind::Lines;
        let cells = if comb {
            usize::from(widget.field.max)
        } else {
            text.chars().count().max(1)
        };
        let cell = w / cells.max(1) as f64;
        let font = (h * 0.72)
            .min(12.0)
            .min(if lines { 12.0 } else { cell * 1.5 })
            .max(0.1);
        let mut y = h - font - 1.0;
        let mut col = 0usize;
        let _ = writeln!(stream, "BT /F {font:.4} Tf");
        for c in text.chars() {
            if lines && (c == '\n' || (col > 0 && (col + 1) as f64 * font * 0.6 > w - 2.0)) {
                col = 0;
                y -= font * 1.15;
                if c == '\n' {
                    continue;
                }
            }
            if y < -font {
                break;
            }
            let x = if comb {
                (col as f64 + 0.5) * cell - font * 0.3
            } else {
                1.0 + col as f64 * font * 0.6
            };
            let byte = u8::try_from(c as u32)
                .ok()
                .filter(|n| *n >= 32)
                .unwrap_or(b'?');
            let _ = writeln!(stream, "1 0 0 1 {x:.4} {y:.4} Tm <{byte:02X}> Tj");
            col += 1;
        }
        stream.push_str("ET\n");
    }
    stream.push('Q');
    Some(format!(
        "<< /Type /XObject /Subtype /Form /BBox [0 0 {w:.4} {h:.4}] /Resources << /Font << /F << /Type /Font /Subtype /Type1 /BaseFont /Courier /Encoding /WinAnsiEncoding >> >> >> /Length {} >>\nstream\n{stream}\nendstream",
        stream.len()
    ))
}

impl Form {
    pub(in crate::serve) fn revision(&self, values: &[String]) -> Option<Vec<u8>> {
        if values.len() != self.widgets.len() {
            return None;
        }
        let mut changes = BTreeMap::<Id, Changes>::new();
        let mut streams = Vec::new();
        let mut used = 0usize;
        let first = self.size;
        let mut stream = |widget: &Widget, text: &str| {
            let id = first.checked_add(u32::try_from(streams.len()).ok()?)?;
            let body = appearance(widget, text)?;
            used = used.checked_add(body.len())?;
            if used > REVISION {
                return None;
            }
            streams.push((id, body));
            Some(format!("{id} 0 R"))
        };
        let mut groups = BTreeMap::new();
        for (widget, value) in self.widgets.iter().zip(values) {
            let f = &widget.field;
            if f.locked && value != &f.value {
                return None;
            }
            if value != &f.value && f.kind != Kind::Radio {
                if groups
                    .insert(widget.owner, value)
                    .is_some_and(|old| old != value)
                {
                    return None;
                }
            }
        }
        for (widget, input) in self.widgets.iter().zip(values) {
            let f = &widget.field;
            let value = groups.get(&widget.owner).copied().unwrap_or(input).as_str();
            let patch = changes.entry(widget.owner).or_default();
            let ap = match &f.kind {
                Kind::Check | Kind::Radio => {
                    let state = match value {
                        "1" => format!("/{}", widget.on),
                        "0" => "/Off".to_owned(),
                        _ => return None,
                    };
                    if value == "1" || f.kind == Kind::Check {
                        patch.insert("V", state.clone());
                    } else {
                        patch.entry("V").or_insert_with(|| "/Off".into());
                    }
                    changes
                        .entry(widget.annotation)
                        .or_default()
                        .insert("AS", state);
                    let off = stream(widget, "0")?;
                    let on = stream(widget, "1")?;
                    format!("<< /N << /Off {off} /{} {on} >> >>", widget.on)
                }
                kind => {
                    let shown = if let Kind::Choice(labels) = kind {
                        if value.is_empty() {
                            patch.insert("V", String::new());
                            patch.insert("I", String::new());
                            ""
                        } else {
                            let index = value.parse::<usize>().ok()?;
                            patch.insert("V", unicode(widget.exports.get(index)?));
                            patch.insert("I", format!("[{index}]"));
                            labels.get(index)?.as_str()
                        }
                    } else {
                        if value.chars().count() > usize::from(f.max) || value.contains('\0') {
                            return None;
                        }
                        patch.insert("V", unicode(value));
                        patch.insert("RV", String::new());
                        value
                    };
                    format!("<< /N {} >>", stream(widget, shown)?)
                }
            };
            let a = changes.entry(widget.annotation).or_default();
            a.insert("AP", ap);
            let obj = self.objects.get(&widget.annotation)?;
            let flags = obj
                .dict()?
                .get("F")
                .and_then(Value::number::<u32>)
                .unwrap_or(0);
            a.insert("F", (flags | 4).to_string());
        }
        let mut offsets = BTreeMap::new();
        let mut out = vec![b'\n'];
        let base = self.base;
        for ((id, generation), patch) in changes {
            let mut patch = patch;
            patch.insert("A", String::new());
            patch.insert("AA", String::new());
            let obj = self.objects.get(&(id, generation))?;
            offsets.insert(id, (base + out.len(), generation));
            out.extend(format!("{id} {generation} obj\n").bytes());
            dictionary(obj, &patch, &mut out)?;
            out.extend_from_slice(b"\nendobj\n");
            if out.len() > REVISION {
                return None;
            }
        }
        let size = self.size.checked_add(u32::try_from(streams.len()).ok()?)?;
        for (id, body) in streams {
            offsets.insert(id, (base + out.len(), 0));
            out.extend(format!("{id} 0 obj\n{body}\nendobj\n").bytes());
        }
        let xref = base + out.len();
        out.extend_from_slice(b"xref\n");
        for (id, (offset, generation)) in offsets {
            out.extend(format!("{id} 1\n{offset:010} {generation:05} n \n").bytes());
        }
        let (root, generation) = self.root;
        let prev = self.prev;
        out.extend(
            format!("trailer\n<< /Size {size} /Root {root} {generation} R /Prev {prev}").bytes(),
        );
        for key in ["ID", "Info"] {
            if let Some(v) = self.trailer.dict()?.get(key) {
                out.extend(format!(" /{key} ").bytes());
                emit(v, &mut out)?;
            }
        }
        out.extend(format!(" >>\nstartxref\n{xref}\n%%EOF\n").bytes());
        (out.len() <= REVISION).then_some(out)
    }
}
