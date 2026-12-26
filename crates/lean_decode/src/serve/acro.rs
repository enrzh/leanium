//! AcroForm is interpreted only by the fenced PDF process.
mod syntax;
mod update;

use lean_ipc::media::fields::{BUDGET, COUNT, Field, Kind, LENGTH};
use lean_sys::papers::Paper;
use std::collections::{BTreeMap, HashSet};
use std::rc::Rc;
use syntax::{File, Id, Value};

struct Widget {
    field: Field,
    owner: Id,
    annotation: Id,
    on: String,
    exports: Vec<String>,
    size: (f64, f64),
}

pub(super) struct Form {
    base: usize,
    size: u32,
    root: Id,
    prev: usize,
    trailer: Value,
    objects: BTreeMap<Id, Rc<Value>>,
    widgets: Vec<Widget>,
}

fn ids(v: &Value) -> Option<Vec<Id>> {
    v.array()?.iter().map(Value::id).collect()
}

// Visit each indirect node once. A repeated node (including a cycle)
// invalidates the form, never the underlying page.
fn tree(file: &mut File<'_>, roots: Vec<Id>, pages: bool) -> Option<Vec<Vec<(Id, Rc<Value>)>>> {
    let mut stack: Vec<(Id, Vec<(Id, Rc<Value>)>)> =
        roots.into_iter().rev().map(|id| (id, Vec::new())).collect();
    let mut seen = HashSet::new();
    let mut leaves = Vec::new();
    while let Some((id, mut path)) = stack.pop() {
        if path.len() >= 24 || !seen.insert(id) || seen.len() > 8192 {
            return None;
        }
        let node = file.object(id)?;
        let d = node.dict()?;
        path.push((id, node.clone()));
        if let Some(kids) = d.get("Kids") {
            let kids = file.resolve(kids, ids)?;
            if stack.len() + kids.len() > 8192 {
                return None;
            }
            stack.extend(kids.into_iter().rev().map(|id| (id, path.clone())));
        } else if pages || d.get("Subtype").and_then(Value::atom) == Some(b"/Widget") {
            leaves.push(path);
            if leaves.len() > if pages { 5000 } else { COUNT } {
                return None;
            }
        }
    }
    Some(leaves)
}

impl Form {
    pub(super) fn read(data: &[u8], paper: &Paper) -> Option<Self> {
        Self::parse(data, |page, rect| paper.widget(page, rect))
    }

    fn parse(data: &[u8], place: impl Fn(usize, [f64; 4]) -> Option<[u16; 4]>) -> Option<Self> {
        let mut file = File::open(data)?;
        let catalog = file.object(file.root)?;
        let root = catalog.dict()?;
        let form = root.get("AcroForm")?;
        let indirect = match form.id() {
            Some(id) => Some(file.object(id)?),
            None => None,
        };
        let d = indirect.as_deref().unwrap_or(form).dict()?;
        if d.contains_key("XFA") {
            return None;
        }
        let need = d.get("NeedAppearances").and_then(Value::atom) == Some(b"true");
        let roots = file.resolve(d.get("Fields")?, ids)?;
        if roots.is_empty() {
            return None;
        }
        let leaves = tree(&mut file, roots, false)?;
        let pages = tree(&mut file, vec![root.get("Pages")?.id()?], true)?;
        let mut locations = BTreeMap::new();
        let mut annotations = 16384usize;
        for (page, path) in pages.iter().enumerate() {
            if let Some(annots) = path.last()?.1.dict()?.get("Annots") {
                let list = file.resolve(annots, |v| {
                    Some(v.array()?.iter().filter_map(Value::id).collect::<Vec<_>>())
                })?;
                annotations = annotations.checked_sub(list.len())?;
                for id in list {
                    locations.insert(id, page);
                }
            }
        }
        let mut widgets = Vec::new();
        let mut budget = BUDGET - 4;
        for path in leaves {
            let &(annotation, ref leaf) = path.last()?;
            let d = leaf.dict()?;
            let Some(&page) = locations.get(&annotation) else {
                continue;
            };
            let flags = d.get("F").and_then(Value::number::<u32>).unwrap_or(0);
            if flags & 35 != 0 {
                continue;
            }
            let inherited = |key: &str| path.iter().rev().find_map(|(_, n)| n.dict()?.get(key));
            let owner = path
                .iter()
                .rev()
                .find(|(_, n)| {
                    n.dict()
                        .is_some_and(|d| d.contains_key("T") || d.contains_key("FT"))
                })?
                .0;
            let ff = match inherited("Ff") {
                Some(v) => file.resolve(v, Value::number::<u32>)?,
                None => 0,
            };
            let bounds = file.resolve(d.get("Rect")?, |v| {
                let [a, b, c, d] = v.array()? else {
                    return None;
                };
                Some([a.number::<f64>()?, b.number()?, c.number()?, d.number()?])
            })?;
            if !bounds.iter().all(|n| n.abs() <= 1e9) {
                continue;
            }
            let size = ((bounds[2] - bounds[0]).abs(), (bounds[3] - bounds[1]).abs());
            let Some(rect) = place(page, bounds) else {
                continue;
            };
            if rect[0] >= rect[2] || rect[1] >= rect[3] {
                continue;
            }
            let normal = d.get("AP").and_then(|v| {
                file.resolve(v, |a| {
                    let n = a.dict()?.get("N")?;
                    Some((
                        n.id(),
                        n.dict().map(|d| d.keys().cloned().collect::<Vec<_>>()),
                    ))
                })
            });
            let mut painted = !need
                && normal.as_ref().is_some_and(|(id, keys)| {
                    keys.is_some()
                        || id.is_some_and(|id| file.object(id).is_some_and(|v| v.dict().is_some()))
                });
            let raw = inherited("V").or_else(|| inherited("DV"));
            let mut on = String::new();
            let mut exports = Vec::new();
            let mut max = LENGTH;
            let (kind, value) = match inherited("FT").and_then(Value::atom) {
                Some(b"/Btn") if ff & 65536 == 0 => {
                    let keys = match normal {
                        Some((Some(id), _)) => file
                            .object(id)
                            .and_then(|v| Some(v.dict()?.keys().cloned().collect()))
                            .unwrap_or_default(),
                        Some((_, Some(keys))) => keys,
                        _ => Vec::new(),
                    };
                    let selected = raw.or_else(|| d.get("AS")).and_then(|v| {
                        file.resolve(v, |v| {
                            Some(
                                std::str::from_utf8(v.atom()?)
                                    .ok()?
                                    .strip_prefix('/')?
                                    .to_owned(),
                            )
                        })
                    });
                    let radio = ff & 32768 != 0;
                    let state = d
                        .get("AS")
                        .and_then(Value::atom)
                        .and_then(|s| std::str::from_utf8(s).ok())
                        .and_then(|s| s.strip_prefix('/'));
                    on = keys
                        .iter()
                        .find(|k| k.as_str() != "Off")
                        .map(String::as_str)
                        .or(state.filter(|s| *s != "Off"))
                        .or(selected.as_deref().filter(|s| !radio && *s != "Off"))
                        .map(str::to_owned)
                        .unwrap_or_else(|| {
                            if radio {
                                annotation.0.to_string()
                            } else {
                                "Yes".into()
                            }
                        });
                    if on.is_empty()
                        || on.len() > 128
                        || !on
                            .bytes()
                            .all(|c| c.is_ascii_graphic() && !b"/()<>[]%".contains(&c))
                    {
                        return None;
                    }
                    let checked = selected.as_ref() == Some(&on);
                    painted &= keys
                        .iter()
                        .any(|k| k == if checked { on.as_str() } else { "Off" });
                    (
                        if radio { Kind::Radio } else { Kind::Check },
                        u8::from(checked).to_string(),
                    )
                }
                Some(b"/Tx") if ff & (8192 | 1048576) == 0 => {
                    if let Some(v) = inherited("MaxLen") {
                        max = file.resolve(v, Value::number::<usize>)?.clamp(1, LENGTH)
                    }
                    let kind = if ff & 4096 != 0 {
                        Kind::Lines
                    } else if ff & (1 << 24) != 0 && inherited("MaxLen").is_some() {
                        Kind::Comb
                    } else {
                        Kind::Text
                    };
                    (
                        kind,
                        raw.and_then(|v| file.resolve(v, Value::text))
                            .unwrap_or_default(),
                    )
                }
                Some(b"/Ch") if ff & (1 << 21) == 0 => {
                    let selected = raw.and_then(|v| file.resolve(v, Value::text));
                    let labels = file.resolve(inherited("Opt")?, |v| {
                        let opts = v.array()?;
                        if opts.len() > 128 {
                            return None;
                        }
                        let mut labels = Vec::new();
                        for opt in opts {
                            let (export, label) = match opt.array() {
                                Some([e, l]) => (e.text()?, l.text()?),
                                _ => (opt.text()?, opt.text()?),
                            };
                            if label.len() > 512 || export.len() > 512 {
                                return None;
                            }
                            labels.push(label);
                            exports.push(export);
                        }
                        Some(labels)
                    })?;
                    let index = exports
                        .iter()
                        .position(|v| Some(v) == selected.as_ref())
                        .map(|i| i.to_string())
                        .unwrap_or_default();
                    (Kind::Choice(labels), index)
                }
                _ => continue,
            };
            let field = Field {
                page: page as u32,
                group: owner.0,
                rect,
                kind,
                value,
                max: max as u16,
                locked: ff & 1 != 0 || flags & 64 != 0,
                required: ff & 2 != 0,
                painted,
            };
            budget = budget.checked_sub(field.cost())?;
            widgets.push(Widget {
                field,
                owner,
                annotation,
                on,
                exports,
                size,
            });
        }
        widgets.sort_by_key(|w| (w.field.page, w.field.rect[1], w.field.rect[0]));
        // Keep only the objects an edit can replace. Release the input
        // buffer and the page tree before answering the first draw.
        let mut objects = BTreeMap::new();
        for widget in &widgets {
            for id in [widget.owner, widget.annotation] {
                objects.insert(id, file.object(id)?);
            }
        }
        Some(Self {
            base: data.len(),
            prev: file.prev,
            root: file.root,
            size: file.size,
            trailer: file.trailer,
            objects,
            widgets,
        })
    }

    pub(super) fn fields(&self) -> Vec<Field> {
        self.widgets.iter().map(|w| w.field.clone()).collect()
    }
}
