//! The form of a PDF file: its fields, and copies of the file with other values.
//!
//! PDFKit could do both, but it cannot save what it has read: a check box or a radio button
//! loses the names and the pictures of its states, so a second look at the copy is wrong, and
//! a file that is signed is no longer. So the structure is read here, and a copy is the file as
//! it is with a revision behind it. PDFKit draws what is in a field, with the fonts for it.
//!
//! All of this is in the fenced process. Actions and scripts are neither run nor told, and
//! stay in the copy as they are.
mod syntax;
mod update;

use lean_ipc::media::fields::{Field, Kind, Notes, BUDGET, BYTES, COUNT, LABEL, LENGTH, OPTIONS};
use lean_ipc::media::MAX_SHEETS;
use lean_sys::papers::Paper;
use std::collections::{BTreeMap, HashSet};
use std::rc::Rc;
use syntax::{Dict, File, Id, Value};

/// Most nodes of a tree of fields or pages, and its depth.
const MAX_NODES: usize = 20_000;
const MAX_DEPTH: usize = 24;
/// Most annotations of all pages.
const MAX_ANNOTATIONS: usize = 40_000;

/// Bits of `Ff`, for all fields and for one kind each.
const READ_ONLY: u32 = 1;
const REQUIRED: u32 = 1 << 1;
const MULTILINE: u32 = 1 << 12;
const PASSWORD: u32 = 1 << 13;
const FILE: u32 = 1 << 20;
const COMB: u32 = 1 << 24;
const RADIO: u32 = 1 << 15;
const BUTTON: u32 = 1 << 16;
const MANY: u32 = 1 << 21;

struct Widget {
    field: Field,
    /// The field, which has the value, and what is seen of it on a page. Often the same.
    owner: Id,
    annotation: Id,
    /// Its `Rect`.
    bounds: [f64; 4],
    /// The state of a button when it is on, and whether the file has a picture of that.
    on: String,
    has_on: bool,
    /// What the options of a choice are in the file.
    exports: Vec<String>,
}

pub(super) struct Form {
    size: u32,
    root: Id,
    prev: usize,
    streamed: bool,
    trailer: Value,
    /// Where the `AcroForm` is, if it is an object.
    form: Option<Id>,
    has_xfa: bool,
    /// Those that a copy can change.
    objects: BTreeMap<Id, Rc<Value>>,
    widgets: Vec<Widget>,
    notes: Notes,
}

type Path = Vec<(Id, Rc<Value>)>;

fn ids(v: &Value) -> Option<Vec<Id>> {
    Some(v.array()?.iter().filter_map(Value::id).collect())
}

/// The leaves of a tree with the nodes on the way to them. Each object is visited once, so a
/// circle ends. `strict`: a tree with something wrong in it is none, as its leaves are counted.
fn leaves(file: &mut File<'_>, roots: Vec<Id>, strict: bool) -> Option<Vec<Path>> {
    let mut stack: Vec<(Id, Path)> = roots.into_iter().rev().take(MAX_NODES).map(|id| (id, Vec::new())).collect();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    while let Some((id, mut path)) = stack.pop() {
        if seen.len() >= MAX_NODES {
            return None;
        }
        let node = if path.len() < MAX_DEPTH && seen.insert(id) { file.object(id) } else { None };
        let Some(node) = node.filter(|n| n.dict().is_some()) else {
            if strict {
                return None;
            }
            continue;
        };
        path.push((id, node.clone()));
        let kids = node.dict().and_then(|d| d.get("Kids")).and_then(|kids| file.resolve(kids, ids));
        match kids {
            Some(kids) if strict || !kids.is_empty() => {
                if stack.len() + kids.len() > MAX_NODES {
                    return None;
                }
                stack.extend(kids.into_iter().rev().map(|id| (id, path.clone())));
            }
            _ => out.push(path),
        }
    }
    Some(out)
}

/// A name without its slash.
fn name(v: &Value) -> Option<String> {
    Some(std::str::from_utf8(v.atom()?).ok()?.strip_prefix('/')?.to_owned())
}

impl Form {
    /// The form of a file that has one. If it cannot be read, there are only the notes.
    pub(super) fn read(data: &[u8], paper: &Paper) -> Self {
        let notes = Notes { encrypted: paper.is_encrypted(), ..Notes::default() };
        let form = if notes.encrypted { None } else { Self::parse(data, paper) };
        form.unwrap_or(Self {
            size: 0,
            root: (0, 0),
            prev: 0,
            streamed: false,
            trailer: Value::Array(Vec::new()),
            form: None,
            has_xfa: false,
            objects: BTreeMap::new(),
            widgets: Vec::new(),
            notes: Notes { unread: !notes.encrypted, ..notes },
        })
    }

    fn parse(data: &[u8], paper: &Paper) -> Option<Self> {
        let mut file = File::open(data)?;
        let catalog = file.object(file.root)?;
        let root = catalog.dict()?;
        let entry = root.get("AcroForm")?;
        let object = match entry.id() {
            Some(id) => file.object(id)?,
            None => catalog.clone(),
        };
        let form = if entry.id().is_some() { object.dict()? } else { entry.dict()? };
        let is_true = |v: Option<&Value>| v.and_then(Value::atom) == Some(&b"true"[..]);
        let needs = is_true(form.get("NeedAppearances"));
        let mut notes = Notes {
            signed: form.get("SigFlags").and_then(Value::number::<u32>).unwrap_or(0) & 1 != 0 || root.contains_key("Perms"),
            calculates: form.contains_key("CO"),
            ..Notes::default()
        };
        let fields = file.resolve(form.get("Fields")?, ids)?;
        let fields = leaves(&mut file, fields, false)?;
        let pages = leaves(&mut file, vec![root.get("Pages")?.id()?], true)?;
        // Else a field could get to another page than the one that is drawn.
        if pages.len() != paper.count() {
            return None;
        }
        // Where each annotation is. One goes through the fields in the order of these lists.
        let mut places = BTreeMap::new();
        for (page, path) in pages.iter().take(MAX_SHEETS).enumerate() {
            let Some(list) = path.last()?.1.dict()?.get("Annots") else { continue };
            for id in file.resolve(list, ids).unwrap_or_default() {
                if places.len() >= MAX_ANNOTATIONS {
                    return None;
                }
                let next = places.len();
                places.entry(id).or_insert((page, next));
            }
        }
        let mut all = Vec::new();
        for path in &fields {
            let Some(&(page, at)) = path.last().and_then(|leaf| places.get(&leaf.0)) else { continue };
            match widget(&mut file, path, needs, |rect| paper.seen(page, rect)) {
                Some(Some(mut widget)) => {
                    widget.field.page = u32::try_from(page).ok()?;
                    all.push((at, widget));
                }
                Some(None) => {}
                None => notes.unread = true,
            }
        }
        all.sort_by_key(|one| one.0);
        let mut left = BUDGET;
        let mut widgets = Vec::new();
        for (_, widget) in all {
            match left.checked_sub(widget.field.cost()) {
                Some(rest) if widgets.len() < COUNT => left = rest,
                _ => {
                    notes.unread = true;
                    break;
                }
            }
            widgets.push(widget);
        }
        let mut objects = BTreeMap::from([(file.root, catalog.clone())]);
        for id in widgets.iter().flat_map(|w| [w.owner, w.annotation]).chain(entry.id()) {
            objects.insert(id, file.object(id)?);
        }
        Some(Self {
            size: file.size,
            root: file.root,
            prev: file.prev,
            streamed: file.streamed,
            form: entry.id(),
            has_xfa: form.contains_key("XFA"),
            trailer: file.trailer,
            objects,
            widgets,
            notes,
        })
    }

    pub(super) fn notes(&self) -> Notes {
        self.notes
    }

    pub(super) fn fields(&self) -> Vec<Field> {
        self.widgets.iter().map(|w| w.field.clone()).collect()
    }

    /// The values as the file has them.
    fn values(&self) -> Vec<&str> {
        self.widgets.iter().map(|w| w.said(&w.field.value)).collect()
    }

    /// What comes after the bytes of the file in a copy with these values. It was opened again,
    /// and has them; else there is none.
    pub(super) fn fill(&self, data: &[u8], paper: &Paper, values: &[String]) -> Option<Vec<u8>> {
        let (revision, values) = self.revision(data.len(), paper, values)?;
        let copy = [data, revision.as_slice()].concat();
        let paper_of_copy = Paper::open(&copy).ok().filter(|p| p.count() == paper.count())?;
        let form = Form::parse(&copy, &paper_of_copy)?;
        (form.values() == values.iter().map(String::as_str).collect::<Vec<_>>()).then_some(revision)
    }
}

impl Widget {
    /// What a value is in the file: for a choice, not the number of the option.
    fn said<'a>(&'a self, value: &'a str) -> &'a str {
        match self.field.kind {
            Kind::Choice(_) => value.parse::<usize>().ok().and_then(|i| self.exports.get(i)).map_or("", String::as_str),
            _ => value,
        }
    }
}

/// Reads a field at a place of a page. `Some(None)`: nothing that is filled in here.
fn widget(file: &mut File<'_>, path: &Path, needs: bool, seen: impl Fn([f64; 4]) -> Option<[f32; 4]>) -> Option<Option<Widget>> {
    let (annotation, leaf) = path.last()?;
    let d = leaf.dict()?;
    let flags = d.get("F").and_then(Value::number::<u32>).unwrap_or(0);
    // Invisible, hidden or not for the screen.
    if d.get("Subtype").and_then(Value::atom) != Some(&b"/Widget"[..]) || flags & (1 | 2 | 32) != 0 {
        return Some(None);
    }
    let inherited = |key: &str| path.iter().rev().find_map(|(_, n)| n.dict()?.get(key));
    // Parts of a field have no name.
    let named = path.iter().rev().find(|(_, n)| n.dict().is_some_and(|d| d.contains_key("T")));
    let owner = named.map_or(*annotation, |n| n.0);
    let ff = match inherited("Ff") {
        Some(v) => file.resolve(v, Value::number::<u32>)?,
        None => 0,
    };
    let bounds: [f64; 4] = file.resolve(d.get("Rect")?, |v| {
        let all: Vec<f64> = v.array()?.iter().map(Value::number).collect::<Option<_>>()?;
        all.try_into().ok()
    })?;
    if !bounds.iter().all(|n| n.abs() <= 1e9) {
        return None;
    }
    let Some(place) = seen(bounds) else { return Some(None) };
    let rect = place.map(|v| (v * 65535.0).round() as u16);
    if rect[0] >= rect[2] || rect[1] >= rect[3] {
        return Some(None);
    }
    let value = inherited("V").filter(|v| v.atom() != Some(&b"null"[..]));
    let mut field = Field {
        page: 0,
        group: owner.0,
        rect,
        kind: Kind::Text,
        value: String::new(),
        max: LENGTH as u16,
        locked: ff & READ_ONLY != 0 || flags & 64 != 0,
        required: ff & REQUIRED != 0,
        painted: false,
    };
    let (mut on, mut has_on, mut exports) = (String::new(), false, Vec::new());
    let kind = file.resolve(inherited("FT")?, name)?;
    // The picture of a field, or the pictures of its states.
    let normal = d.get("AP").and_then(|v| file.resolve(v, |v| Some((v.dict()?.get("N")?.id(), states(v.dict()?.get("N")?)))));
    let (picture, states) = match normal {
        Some((Some(id), _)) if file.is_stream(id) => (true, Vec::new()),
        Some((Some(id), _)) => (false, file.object(id).map(|v| states(&v)).unwrap_or_default()),
        Some((None, states)) => (false, states),
        None => (false, Vec::new()),
    };
    match kind.as_str() {
        "Btn" if ff & BUTTON == 0 => {
            let is_radio = ff & RADIO != 0;
            field.kind = if is_radio { Kind::Radio } else { Kind::Check };
            // What is seen counts. Without that, what the field says.
            let state = d.get("AS").or(value).and_then(|v| file.resolve(v, name));
            let state = state.filter(|s| s != "Off");
            let own = states.iter().find(|s| *s != "Off").cloned();
            has_on = own.is_some();
            let usual = || if is_radio { annotation.0.to_string() } else { "Yes".to_owned() };
            on = own.or_else(|| state.clone().filter(|_| !is_radio || d.contains_key("AS"))).unwrap_or_else(usual);
            if on.is_empty() || on.len() > 128 || !on.bytes().all(|c| c.is_ascii_graphic()) {
                return None;
            }
            field.value = u8::from(state.as_ref() == Some(&on)).to_string();
            field.painted = has_on && !needs;
        }
        "Tx" if ff & (PASSWORD | FILE) == 0 => {
            let max = inherited("MaxLen").and_then(|v| file.resolve(v, Value::number::<usize>));
            field.max = max.unwrap_or(LENGTH).clamp(1, LENGTH) as u16;
            field.kind = match () {
                _ if ff & MULTILINE != 0 => Kind::Lines,
                _ if ff & COMB != 0 && max.is_some() => Kind::Comb,
                _ => Kind::Text,
            };
            field.painted = picture && !needs;
            if let Some(value) = value {
                match file.resolve(value, Value::text) {
                    Some(text) => field.value = text,
                    // Too long, or no text. It is seen as it is, and stays.
                    None => (field.locked, field.painted) = (true, true),
                }
            }
        }
        "Ch" if ff & MANY == 0 => {
            let chosen = match value {
                Some(v) => file.resolve(v, one_text)?,
                None => String::new(),
            };
            let mut labels = Vec::new();
            if let Some(options) = inherited("Opt") {
                (labels, exports) = file.resolve(options, options_of)?;
            }
            // The user may have put in something else.
            if !chosen.is_empty() && !exports.contains(&chosen) {
                if chosen.len() > LABEL || labels.len() >= OPTIONS {
                    return None;
                }
                labels.push(chosen.clone());
                exports.push(chosen.clone());
            }
            let at = exports.iter().position(|e| *e == chosen && value.is_some());
            field.value = at.map(|i| i.to_string()).unwrap_or_default();
            field.kind = Kind::Choice(labels);
            field.painted = picture && !needs;
        }
        _ => return Some(None),
    }
    if field.value.len() > BYTES {
        return None;
    }
    Some(Some(Widget { field, owner, annotation: *annotation, bounds, on, has_on, exports }))
}

/// The names in a dictionary of pictures.
fn states(v: &Value) -> Vec<String> {
    v.dict().map(|d: &Dict| d.keys().cloned().collect()).unwrap_or_default()
}

/// A text, also if it is the only one of a list.
fn one_text(v: &Value) -> Option<String> {
    match v.array() {
        Some([]) => Some(String::new()),
        Some([one]) => one.text(),
        Some(_) => None,
        None => v.text(),
    }
}

/// The labels of the options, and what they are in the file.
fn options_of(v: &Value) -> Option<(Vec<String>, Vec<String>)> {
    let all = v.array().filter(|all| all.len() <= OPTIONS)?;
    let pairs = all.iter().map(|option| {
        let (export, label) = match option.array() {
            Some([export, label]) => (export.text()?, label.text()?),
            _ => (option.text()?, option.text()?),
        };
        (label.len() <= LABEL && export.len() <= LABEL).then_some((label, export))
    });
    Some(pairs.collect::<Option<Vec<_>>>()?.into_iter().unzip())
}
