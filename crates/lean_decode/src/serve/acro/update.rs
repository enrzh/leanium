//! What comes behind a file so that its fields have other values: the objects that change,
//! new pictures of the fields, and a cross-reference section that leads on to the older ones.
//! That is a table or a stream, as the file has them. Only what the user has changed is in it.
use super::{leaves, File, Form, Id, Kind, Value, Widget};
use lean_ipc::media::fields::REVISION;
use lean_sys::papers::{Face, Paper};
use std::collections::BTreeMap;
use std::fmt::Write;

/// Entries of a dictionary that are replaced. An empty one is taken out.
type Changes = BTreeMap<&'static str, Vec<u8>>;

/// Writes a value. `number` says what an object is called there.
fn emit(v: &Value, out: &mut Vec<u8>, number: &mut dyn FnMut(Id) -> Id) -> Option<()> {
    match v {
        Value::Ref(id) => {
            let (n, g) = number(*id);
            out.extend(format!("{n} {g} R").bytes());
        }
        Value::Array(a) => {
            out.push(b'[');
            for item in a {
                emit(item, out, number)?;
                out.push(b' ');
            }
            out.push(b']');
        }
        Value::Dict(_) => dictionary(v, &Changes::new(), out, number)?,
        Value::Atom(a) => {
            // Nothing else is a value.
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

fn dictionary(v: &Value, patch: &Changes, out: &mut Vec<u8>, number: &mut dyn FnMut(Id) -> Id) -> Option<()> {
    out.extend_from_slice(b"<<");
    for (k, item) in v.dict()? {
        if !patch.contains_key(k.as_str()) {
            out.extend(format!(" /{k} ").bytes());
            emit(item, out, number)?;
        }
    }
    for (k, value) in patch.iter().filter(|(_, value)| !value.is_empty()) {
        out.extend(format!(" /{k} ").bytes());
        out.extend_from_slice(value);
    }
    out.extend_from_slice(b" >>");
    Some(())
}

/// A text as UTF-16.
fn unicode(text: &str) -> Vec<u8> {
    let mut s = String::from("<FEFF");
    for c in text.encode_utf16() {
        let _ = write!(s, "{c:04X}");
    }
    s.push('>');
    s.into_bytes()
}

/// Whether PDFKit may have no font for a text behind the fence: those of Latin, Greek and
/// Cyrillic are there, and most signs.
fn is_far(text: &str) -> bool {
    text.chars().any(|c| c >= '\u{590}' && !('\u{1e00}'..'\u{2c00}').contains(&c))
}

/// The mark of a button whose picture the file does not have.
fn mark(widget: &Widget) -> String {
    let [x, y, right, top] = widget.bounds;
    let (w, h) = ((right - x).abs(), (top - y).abs());
    let side = w.min(h);
    let at = |across: f64, up: f64| format!("{:.3} {:.3}", w / 2.0 + side * across, h / 2.0 + side * up);
    let drawing = if widget.field.kind == Kind::Radio {
        // Four curves that look like a circle.
        let (r, c) = (0.25, 0.138);
        format!(
            "{} m {} {} {} c {} {} {} c {} {} {} c {} {} {} c f",
            at(r, 0.0),
            at(r, c), at(c, r), at(0.0, r),
            at(-c, r), at(-r, c), at(-r, 0.0),
            at(-r, -c), at(-c, -r), at(0.0, -r),
            at(c, -r), at(r, -c), at(r, 0.0)
        )
    } else {
        format!("{:.3} w {} m {} l {} l S", side * 0.1, at(-0.3, 0.0), at(-0.1, -0.25), at(0.3, 0.28))
    };
    picture(w, h, &format!("0 G 0 g {drawing}"))
}

fn picture(w: f64, h: f64, drawing: &str) -> String {
    format!(
        "<< /Type /XObject /Subtype /Form /BBox [0 0 {w:.3} {h:.3}] /Resources << >> /Length {} >>\nstream\n{drawing}\nendstream",
        drawing.len()
    )
}

/// The new objects, with numbers from `first` on.
struct Made {
    first: u32,
    all: Vec<Vec<u8>>,
}

impl Made {
    /// Keeps a number for an object that comes later.
    fn keep(&mut self) -> Option<u32> {
        let number = self.first.checked_add(u32::try_from(self.all.len()).ok()?)?;
        self.all.push(Vec::new());
        Some(number)
    }

    fn put(&mut self, number: u32, body: Vec<u8>) -> Option<()> {
        *self.all.get_mut(number.checked_sub(self.first)? as usize)? = body;
        Some(())
    }

    fn add(&mut self, body: Vec<u8>) -> Option<u32> {
        let number = self.keep()?;
        self.put(number, body)?;
        Some(number)
    }

    /// Takes the pages of a file over as pictures of fields, with all that they need.
    fn take(&mut self, faces: &[u8], count: usize) -> Option<Vec<u32>> {
        let mut file = File::open(faces)?;
        let catalog = file.object(file.root)?;
        let pages = leaves(&mut file, vec![catalog.dict()?.get("Pages")?.id()?], true)?;
        if pages.len() != count {
            return None;
        }
        let mut moved = Moved::default();
        let mut out = Vec::new();
        let mut size = 0usize;
        for path in &pages {
            let page = path.last()?.1.dict()?;
            let (about, bytes) = file.stream(page.get("Contents")?.id()?)?;
            let mut number = |id| moved.number(self, id);
            let mut patch = Changes::from([
                ("Type", b"/XObject".to_vec()),
                ("Subtype", b"/Form".to_vec()),
                ("Length", bytes.len().to_string().into_bytes()),
            ]);
            // Such a page lies where the field is, so its box is the one of the picture.
            for (key, from) in [("BBox", "MediaBox"), ("Resources", "Resources")] {
                let mut value = Vec::new();
                emit(page.get(from)?, &mut value, &mut number)?;
                patch.insert(key, value);
            }
            let mut body = Vec::new();
            dictionary(&about, &patch, &mut body, &mut number)?;
            stream(&mut body, bytes);
            size += body.len();
            out.push(self.add(body)?);
            while let Some((id, new)) = moved.open.pop() {
                let mut number = |id| moved.number(self, id);
                let mut body = Vec::new();
                if file.is_stream(id) {
                    let (about, bytes) = file.stream(id)?;
                    let patch = Changes::from([("Length", bytes.len().to_string().into_bytes())]);
                    dictionary(&about, &patch, &mut body, &mut number)?;
                    stream(&mut body, bytes);
                } else {
                    emit(file.object(id)?.as_ref(), &mut body, &mut number)?;
                }
                size += body.len();
                self.put(new, body)?;
                if size > REVISION {
                    return None;
                }
            }
        }
        Some(out)
    }
}

/// The objects that are taken over from another file.
#[derive(Default)]
struct Moved {
    /// The number that each has here.
    known: BTreeMap<u32, u32>,
    /// Those that are not here yet.
    open: Vec<(Id, u32)>,
}

impl Moved {
    fn number(&mut self, made: &mut Made, id: Id) -> Id {
        let new = *self.known.entry(id.0).or_insert_with(|| {
            // There is no object 0, so without a number left nothing comes of it.
            let new = made.keep().unwrap_or(0);
            self.open.push((id, new));
            new
        });
        (new, 0)
    }
}

fn stream(body: &mut Vec<u8>, bytes: &[u8]) {
    body.extend_from_slice(b"\nstream\n");
    body.extend_from_slice(bytes);
    body.extend_from_slice(b"\nendstream");
}

fn same(id: Id) -> Id {
    id
}

impl Form {
    /// The bytes behind a file of this length, and the values that all fields have then.
    pub(super) fn revision(&self, base: usize, paper: &Paper, values: &[String]) -> Option<(Vec<u8>, Vec<String>)> {
        if values.len() != self.widgets.len() {
            return None;
        }
        let new = self.settle(values)?;
        let mut changes = BTreeMap::<Id, Changes>::new();
        let mut made = Made { first: self.size, all: Vec::new() };
        let mut faces = Vec::new();
        let mut far = false;
        let mut after: Vec<String> = self.widgets.iter().map(|w| w.said(&w.field.value).to_owned()).collect();
        for (widget, after) in self.widgets.iter().zip(&mut after) {
            let Some(value) = new.get(&widget.owner) else { continue };
            // A part of a field that has the value itself, which would hide the new one.
            if widget.annotation != widget.owner {
                changes.entry(widget.annotation).or_default().insert("V", Vec::new());
            }
            if matches!(widget.field.kind, Kind::Check | Kind::Radio) {
                let is_on = value.as_deref() == Some(widget.on.as_str());
                let state = value.as_deref().unwrap_or("Off");
                *after = u8::from(is_on).to_string();
                changes.entry(widget.owner).or_default().insert("V", format!("/{state}").into_bytes());
                let patch = changes.entry(widget.annotation).or_default();
                let shown = if is_on { state } else { "Off" };
                patch.insert("AS", format!("/{shown}").into_bytes());
                if !widget.has_on {
                    let on = made.add(mark(widget).into_bytes())?;
                    let off = made.add(picture(1.0, 1.0, "").into_bytes())?;
                    patch.insert("AP", format!("<< /N << /{} {on} 0 R /Off {off} 0 R >> >>", widget.on).into_bytes());
                }
                continue;
            }
            let value = value.as_deref().unwrap_or("");
            let patch = changes.entry(widget.owner).or_default();
            let shown = if let Kind::Choice(labels) = &widget.field.kind {
                let index = value.parse::<usize>().ok();
                *after = widget.said(value).to_owned();
                patch.insert("V", index.map(|_| unicode(after)).unwrap_or_default());
                patch.insert("I", index.map(|i| format!("[{i}]").into_bytes()).unwrap_or_default());
                match index {
                    Some(i) => labels.get(i)?.as_str(),
                    None => "",
                }
            } else {
                value.clone_into(after);
                patch.insert("V", unicode(value));
                // The same with styles.
                patch.insert("RV", Vec::new());
                value
            };
            far |= is_far(shown);
            let page = widget.field.page as usize;
            faces.push((widget, Face { page, rect: widget.bounds, text: shown.to_owned() }));
        }
        if !faces.is_empty() {
            let (widgets, faces): (Vec<&Widget>, Vec<Face>) = faces.into_iter().unzip();
            let pictures = made.take(&paper.faces(&faces)?, faces.len())?;
            for (widget, picture) in widgets.into_iter().zip(pictures) {
                changes.entry(widget.annotation).or_default().insert("AP", format!("<< /N {picture} 0 R >>").into_bytes());
            }
        }
        self.change_form(far, &mut changes)?;
        Some((self.write(base, &changes, made.all)?, after))
    }

    /// The new values by field: the state of a button, or `None` if it is off, and for others
    /// what was told. Fails if two parts of a field are to have different ones.
    fn settle(&self, values: &[String]) -> Option<BTreeMap<Id, Option<String>>> {
        let mut new: BTreeMap<Id, Option<String>> = BTreeMap::new();
        for (widget, value) in self.widgets.iter().zip(values).filter(|(w, value)| **value != w.field.value) {
            let f = &widget.field;
            if f.locked {
                return None;
            }
            let value = match &f.kind {
                Kind::Check | Kind::Radio => match value.as_str() {
                    "1" => Some(widget.on.clone()),
                    "0" => None,
                    _ => return None,
                },
                Kind::Choice(labels) => {
                    let known = value.is_empty() || value.parse::<usize>().is_ok_and(|i| i < labels.len());
                    Some(value.clone()).filter(|_| known).map(Some)?
                }
                _ => {
                    let fits = value.encode_utf16().count() <= usize::from(f.max) && !value.contains('\0');
                    Some(value.clone()).filter(|_| fits).map(Some)?
                }
            };
            match new.get(&widget.owner) {
                // Of the buttons of a group one goes off and another one on.
                Some(None) => {
                    new.insert(widget.owner, value);
                }
                Some(Some(old)) if value.as_ref().is_some_and(|v| v != old) => return None,
                Some(Some(_)) => {}
                None => {
                    new.insert(widget.owner, value);
                }
            }
        }
        (!new.is_empty()).then_some(new)
    }

    /// What has to change in the `AcroForm` itself.
    fn change_form(&self, far: bool, changes: &mut BTreeMap<Id, Changes>) -> Option<()> {
        let mut patch = Changes::new();
        if self.has_xfa {
            // The same form once more, with the old values. Who knows it would show those.
            patch.insert("XFA", Vec::new());
        }
        if far {
            // Whoever has the fonts shall draw the fields anew.
            patch.insert("NeedAppearances", b"true".to_vec());
        }
        if patch.is_empty() {
            return Some(());
        }
        if let Some(id) = self.form {
            changes.entry(id).or_default().append(&mut patch);
            return Some(());
        }
        let mut form = Vec::new();
        dictionary(self.objects.get(&self.root)?.dict()?.get("AcroForm")?, &patch, &mut form, &mut same)?;
        changes.entry(self.root).or_default().insert("AcroForm", form);
        Some(())
    }

    fn write(&self, base: usize, changes: &BTreeMap<Id, Changes>, made: Vec<Vec<u8>>) -> Option<Vec<u8>> {
        let mut offsets = BTreeMap::new();
        let mut out = vec![b'\n'];
        for (id, patch) in changes {
            offsets.insert(id.0, (base.checked_add(out.len())?, id.1));
            out.extend(format!("{} {} obj\n", id.0, id.1).bytes());
            dictionary(self.objects.get(id)?, patch, &mut out, &mut same)?;
            out.extend_from_slice(b"\nendobj\n");
        }
        let mut next = self.size;
        for body in made {
            offsets.insert(next, (base.checked_add(out.len())?, 0));
            out.extend(format!("{next} 0 obj\n").bytes());
            out.extend_from_slice(&body);
            out.extend_from_slice(b"\nendobj\n");
            next = next.checked_add(1)?;
        }
        let at = base.checked_add(out.len())?;
        let mut patch = Changes::from([("Prev", self.prev.to_string().into_bytes())]);
        // As before: what the file is called, who made it, where it begins.
        for key in ["ID", "Info", "Root"] {
            if let Some(value) = self.trailer.dict()?.get(key) {
                let mut bytes = Vec::new();
                emit(value, &mut bytes, &mut same)?;
                patch.insert(key, bytes);
            }
        }
        let trailer = Value::Dict(Default::default());
        if self.streamed {
            offsets.insert(next, (at, 0));
            let (mut table, mut index) = (Vec::new(), String::new());
            for (id, (offset, generation)) in &offsets {
                table.push(1);
                table.extend_from_slice(&u32::try_from(*offset).ok()?.to_be_bytes());
                table.extend_from_slice(&generation.to_be_bytes());
                let _ = write!(index, "{id} 1 ");
            }
            patch.insert("Type", b"/XRef".to_vec());
            patch.insert("W", b"[1 4 2]".to_vec());
            patch.insert("Index", format!("[{index}]").into_bytes());
            patch.insert("Size", next.checked_add(1)?.to_string().into_bytes());
            patch.insert("Length", table.len().to_string().into_bytes());
            out.extend(format!("{next} 0 obj\n").bytes());
            dictionary(&trailer, &patch, &mut out, &mut same)?;
            stream(&mut out, &table);
            out.extend_from_slice(b"\nendobj\n");
        } else {
            out.extend_from_slice(b"xref\n");
            for (id, (offset, generation)) in &offsets {
                // Ten digits are all there is room for.
                u32::try_from(*offset).ok()?;
                out.extend(format!("{id} 1\n{offset:010} {generation:05} n \n").bytes());
            }
            patch.insert("Size", next.to_string().into_bytes());
            out.extend_from_slice(b"trailer\n");
            dictionary(&trailer, &patch, &mut out, &mut same)?;
        }
        out.extend(format!("\nstartxref\n{at}\n%%EOF\n").bytes());
        (out.len() <= REVISION).then_some(out)
    }
}
