//! Form controls: what they are, what they hold and what a form sends.
//!
//! The document has no separate state for controls (`lean_js` and
//! `lean_layout` agree on that): the current value of an `<input>` is its
//! `value` attribute, `checked` and `selected` say what is chosen, and the
//! value of a `<textarea>` is its text until somebody changes it.

use std::collections::HashMap;

use std::io::{self, Read};
use std::rc::Rc;

use encoding_rs::Encoding;
use lean_dom::{atoms as a, Atom, Document, NodeId};
use lean_net::UploadBody;
use lean_style::Url;

use super::files::{Chosen, Held, Made, PickedFile};
use crate::shadow::{above, around, below};
use crate::urls::encode;

/// Bytes of a file that are read at once: another process may have to hand them over.
const READ: usize = 256 << 10;

/// What a form sends with POST.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FormBody {
    /// Its `Content-Type`.
    pub kind: String,
    /// The bytes.
    pub bytes: Vec<u8>,
    /// Files that belong in between: before which byte each comes. They are read
    /// while they are sent.
    pub files: Vec<(usize, PickedFile)>,
}

impl FormBody {
    /// The body with its files. It fails if one is not the one any more that
    /// was chosen, also while it is sent.
    pub(crate) fn upload(&self) -> Result<UploadBody, String> {
        let mut total = self.bytes.len() as u64;
        let mut parts = Vec::with_capacity(self.files.len());
        for (at, file) in &self.files {
            total += file.size().map_err(|e| format!("cannot read a file: {e}"))?;
            parts.push((*at, file.clone()));
        }
        let bytes: std::sync::Arc<[u8]> = self.bytes.as_slice().into();
        Ok(UploadBody::from_opener(Some(total), move || {
            let piece = |from: usize, to: usize| {
                let mut piece = io::Cursor::new(bytes.clone());
                piece.set_position(from as u64);
                piece.take((to - from) as u64)
            };
            let (mut all, mut from): (Box<dyn Read + Send>, _) = (Box::new(io::empty()), 0);
            for (at, file) in &parts {
                all = Box::new(all.chain(piece(from, *at)).chain(file.reader()?));
                from = *at;
            }
            Ok(Box::new(all.chain(piece(from, bytes.len()))))
        }))
    }

    /// All of it at once, for a process that cannot send files itself. At most `most` bytes.
    pub(crate) fn whole(&self, most: usize) -> Result<Vec<u8>, String> {
        // Count all fields and files before reading anything through the broker.
        // In particular a closing boundary must not double a near-limit buffer.
        let failed = |e| format!("cannot read a file: {e}");
        let mut total = self.bytes.len();
        if total > most {
            return Err("the form is too large to be sent from here".into());
        }
        for (_, file) in &self.files {
            let size = usize::try_from(file.size().map_err(failed)?).unwrap_or(usize::MAX);
            total = total.checked_add(size).filter(|n| *n <= most).ok_or("the files are too large to be sent from here")?;
        }
        let mut all = Vec::with_capacity(total);
        let mut from = 0;
        let mut put = |all: &mut Vec<u8>, to: usize| -> Result<(), &'static str> {
            let bytes = self.bytes.get(std::mem::replace(&mut from, to)..to).ok_or("a file that is nowhere in the form")?;
            if bytes.len() > total.saturating_sub(all.len()) {
                return Err("the form changed size");
            }
            all.extend_from_slice(bytes);
            Ok(())
        };
        for (at, file) in &self.files {
            put(&mut all, *at)?;
            let size = usize::try_from(file.size().map_err(failed)?).unwrap_or(usize::MAX);
            let begin = all.len();
            let end = begin.checked_add(size).filter(|end| *end <= total).ok_or("the files are too large to be sent from here")?;
            all.resize(end, 0);
            let mut start = 0;
            for part in all[begin..].chunks_mut(READ) {
                file.read_at(start, part).map_err(failed)?;
                start += part.len() as u64;
            }
        }
        put(&mut all, self.bytes.len())?;
        Ok(all)
    }
}

/// What one control sends under its name.
pub(crate) struct Entry {
    name: String,
    value: String,
    /// It is a file, or none if nothing was chosen.
    file: Option<Option<Upload>>,
}

struct Upload {
    mime: String,
    content: Content,
}

enum Content {
    Picked(PickedFile),
    Made(Rc<Made>),
}

impl Entry {
    fn upload(name: String, file: &Held) -> Self {
        let (value, mime, content) = match file {
            Held::Picked(f) => (f.name(), known_type(&f.name()).unwrap_or_default().to_owned(), Content::Picked(f.clone())),
            Held::Made(m) => (m.name.clone(), m.mime.clone(), Content::Made(m.clone())),
        };
        Entry { name, value, file: Some(Some(Upload { mime, content })) }
    }

    fn text(name: String, value: String) -> Entry {
        Entry { name, value, file: None }
    }
}

/// Where a form goes.
#[derive(Debug)]
pub(crate) struct Submission {
    pub url: Url,
    pub body: Option<FormBody>,
    /// The `target`.
    pub window: String,
}

/// A field that text is typed into.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TextKind {
    Line,
    Password,
    Area,
}

fn html(doc: &Document, node: NodeId) -> Option<Atom> {
    doc.tag(node).filter(|_| doc.is_html_element(node))
}

/// The type of an `<input>`, lower case.
pub(crate) fn input_type(doc: &Document, node: NodeId) -> Option<String> {
    (html(doc, node) == Some(a::INPUT)).then(|| {
        let kind = doc.attr(node, a::TYPE).unwrap_or("").trim().to_ascii_lowercase();
        if kind.is_empty() { "text".into() } else { kind }
    })
}

pub(crate) fn text_kind(doc: &Document, node: NodeId) -> Option<TextKind> {
    if html(doc, node) == Some(a::TEXTAREA) {
        return Some(TextKind::Area);
    }
    match input_type(doc, node)?.as_str() {
        "password" => Some(TextKind::Password),
        "checkbox" | "radio" | "submit" | "reset" | "button" | "file" | "image" | "hidden" | "range" | "color" => None,
        _ => Some(TextKind::Line),
    }
}

/// Whether an element is an editing host.
pub(crate) fn is_editable(doc: &Document, node: NodeId) -> bool {
    let value = doc.attr_by_name(node, "contenteditable").filter(|_| html(doc, node).is_some());
    value.is_some_and(|v| ["", "true", "plaintext-only"].iter().any(|k| v.eq_ignore_ascii_case(k)))
}

/// Whether one types into an element, so that it always shows its focus.
pub(crate) fn takes_text(doc: &Document, node: NodeId) -> bool {
    text_kind(doc, node).is_some() || is_editable(doc, node)
}

pub(crate) fn is_checkable(doc: &Document, node: NodeId) -> bool {
    input_type(doc, node).is_some_and(|t| t == "checkbox" || t == "radio")
}

pub(crate) fn is_disabled(doc: &Document, node: NodeId) -> bool {
    let off = |n| doc.attr(n, a::DISABLED).is_some();
    match html(doc, node) {
        Some(a::BUTTON | a::INPUT | a::SELECT | a::TEXTAREA) => {
            off(node) || doc.disabled_by_fieldset(node)
        }
        Some(a::OPTION | a::OPTGROUP) => {
            off(node) || doc.parent(node).is_some_and(|p| html(doc, p) == Some(a::OPTGROUP) && off(p))
        }
        _ => false,
    }
}

/// What a control holds, as a form would send it.
pub(crate) fn value(doc: &Document, node: NodeId) -> String {
    match html(doc, node) {
        Some(a::TEXTAREA) => doc.textarea_value(node),
        Some(a::SELECT) => chosen(doc, node).map(|o| option_value(doc, o)).unwrap_or_default(),
        Some(a::INPUT) => {
            let fallback = if is_checkable(doc, node) { "on" } else { "" };
            doc.current_value(node).unwrap_or(fallback).to_owned()
        }
        _ => doc.attr(node, a::VALUE).unwrap_or("").to_owned(),
    }
}

pub(crate) fn options(doc: &Document, select: NodeId) -> Vec<NodeId> {
    doc.descendants(select).filter(|&n| html(doc, n) == Some(a::OPTION)).take(5000).collect()
}

pub(crate) fn option_label(doc: &Document, option: NodeId) -> String {
    let own = doc.attr_by_name(option, "label").filter(|l| !l.is_empty()).map(str::to_owned);
    let text = own.unwrap_or_else(|| doc.text_content(option));
    text.split_ascii_whitespace().collect::<Vec<_>>().join(" ")
}

pub(super) fn option_value(doc: &Document, option: NodeId) -> String {
    match doc.attr(option, a::VALUE) {
        Some(v) => v.to_owned(),
        None => doc.text_content(option).split_ascii_whitespace().collect::<Vec<_>>().join(" "),
    }
}

/// Only single-row drop-downs default to their first enabled option.
pub(crate) fn chosen(doc: &Document, select: NodeId) -> Option<NodeId> {
    let all = options(doc, select);
    if doc.attr(select, a::MULTIPLE).is_some() {
        return all
            .into_iter()
            .find(|&o| doc.attr(o, a::SELECTED).is_some());
    }
    let selected = all.iter().rev().find(|&&o| doc.attr(o, a::SELECTED).is_some());
    let first = || {
        if doc.shows_no_option(select)
            || doc
                .attr(select, a::SIZE)
                .and_then(|s| s.trim().parse::<usize>().ok())
                .is_some_and(|n| n > 1)
        {
            return None;
        }
        all.iter().find(|&&o| !is_disabled(doc, o))
    };
    selected.or_else(first).copied()
}

/// The root of the tree a node is in: the document or a shadow root.
pub(super) fn tree_of(doc: &Document, node: NodeId) -> NodeId {
    doc.containing_shadow_root(node).unwrap_or(doc.root())
}

/// The element with an id in the tree of `node`.
fn by_id(doc: &Document, node: NodeId, id: &str) -> Option<NodeId> {
    let id = doc.atom(id)?;
    doc.descendants(tree_of(doc, node)).find(|&n| doc.id(n) == Some(id))
}

/// The form a control belongs to.
pub(crate) fn form_of(doc: &Document, node: NodeId) -> Option<NodeId> {
    match doc.attr_by_name(node, "form") {
        Some(id) => by_id(doc, node, id).filter(|&n| html(doc, n) == Some(a::FORM)),
        None => std::iter::once(node).chain(doc.ancestors(node)).find(|&n| html(doc, n) == Some(a::FORM)),
    }
}

/// The controls of a form in document order.
pub(crate) fn controls(doc: &Document, form: NodeId) -> Vec<NodeId> {
    doc.descendants(tree_of(doc, form))
        .filter(|&n| matches!(html(doc, n), Some(a::INPUT | a::BUTTON | a::SELECT | a::TEXTAREA)))
        .filter(|&n| form_of(doc, n) == Some(form))
        .collect()
}

pub(crate) fn is_submit(doc: &Document, node: NodeId) -> bool {
    match html(doc, node) {
        Some(a::BUTTON) => {
            let kind = doc.attr(node, a::TYPE).unwrap_or("");
            kind.eq_ignore_ascii_case("submit")
                || (!kind.eq_ignore_ascii_case("button")
                    && !kind.eq_ignore_ascii_case("reset")
                    && doc.attr_by_name(node, "command").is_none()
                    && doc.attr_by_name(node, "commandfor").is_none())
        }
        Some(a::INPUT) => input_type(doc, node).is_some_and(|t| t == "submit" || t == "image"),
        _ => false,
    }
}

pub(crate) fn is_reset(doc: &Document, node: NodeId) -> bool {
    match html(doc, node) {
        Some(a::BUTTON) => doc.attr(node, a::TYPE).is_some_and(|t| t.eq_ignore_ascii_case("reset")),
        Some(a::INPUT) => input_type(doc, node).as_deref() == Some("reset"),
        _ => false,
    }
}

/// The control a `<label>` is for.
pub(crate) fn label_target(doc: &Document, label: NodeId) -> Option<NodeId> {
    let labelable = |n: &NodeId| match html(doc, *n) {
        Some(a::BUTTON | a::SELECT | a::TEXTAREA) => true,
        Some(a::INPUT) => input_type(doc, *n).is_some_and(|t| t != "hidden"),
        _ => false,
    };
    match doc.attr_by_name(label, "for") {
        Some(id) => by_id(doc, label, id).filter(labelable),
        None => doc.descendants(label).find(labelable),
    }
}

/// The radio buttons that exclude each other with this one, itself included.
pub(crate) fn radio_group(doc: &Document, node: NodeId) -> Vec<NodeId> {
    let Some(name) = doc.attr(node, a::NAME).filter(|n| !n.is_empty()) else {
        return vec![node];
    };
    let form = form_of(doc, node);
    doc.descendants(tree_of(doc, node))
        .filter(|&n| {
            input_type(doc, n).as_deref() == Some("radio")
                && doc.attr(n, a::NAME) == Some(name)
                && form_of(doc, n) == form
        })
        .collect()
}

/// The groups of all radio buttons with a name in the tree that `root` stands for.
pub(super) fn radio_groups(doc: &Document, root: NodeId) -> Vec<Vec<NodeId>> {
    let mut out: Vec<Vec<NodeId>> = Vec::new();
    let mut known: HashMap<(&str, Option<NodeId>), usize> = HashMap::new();
    // Looking for an id goes through the whole tree.
    let mut named: HashMap<&str, Option<NodeId>> = HashMap::new();
    for n in doc.descendants(root) {
        if input_type(doc, n).as_deref() != Some("radio") {
            continue;
        }
        let Some(name) = doc.attr(n, a::NAME).filter(|n| !n.is_empty()) else { continue };
        let form = match doc.attr_by_name(n, "form") {
            Some(id) => *named.entry(id).or_insert_with(|| form_of(doc, n)),
            None => form_of(doc, n),
        };
        let at = *known.entry((name, form)).or_insert_with(|| {
            out.push(Vec::new());
            out.len() - 1
        });
        out[at].push(n);
    }
    out
}

/// Names and values a form sends, after "constructing the entry list" of the
/// HTML standard.
fn entries(doc: &Document, form: NodeId, submitter: Option<NodeId>, files: &Chosen, encoding: &'static Encoding) -> Vec<Entry> {
    let mut out = Vec::new();
    for n in controls(doc, form) {
        if is_disabled(doc, n) {
            continue;
        }
        let kind = input_type(doc, n);
        let button = html(doc, n) == Some(a::BUTTON)
            || kind.as_deref().is_some_and(|k| matches!(k, "submit" | "button" | "reset" | "image"));
        if button && submitter != Some(n) {
            continue;
        }
        if is_checkable(doc, n) && doc.attr(n, a::CHECKED).is_none() {
            continue;
        }
        let name = doc.attr(n, a::NAME).unwrap_or("").to_owned();
        if kind.as_deref() == Some("image") {
            let prefix = if name.is_empty() { String::new() } else { format!("{name}.") };
            out.push(Entry::text(format!("{prefix}x"), "0".into()));
            out.push(Entry::text(format!("{prefix}y"), "0".into()));
            continue;
        }
        if name.is_empty() {
            continue;
        }
        if kind.as_deref() == Some("hidden") && name.eq_ignore_ascii_case("_charset_") {
            out.push(Entry::text(name, encoding.name().to_owned()));
            continue;
        }
        if kind.as_deref() == Some("file") {
            let chosen = files.of(n);
            for file in chosen {
                out.push(Entry::upload(name.clone(), file));
            }
            if chosen.is_empty() {
                out.push(Entry { name, value: String::new(), file: Some(None) });
            }
            continue;
        }
        if html(doc, n) == Some(a::SELECT) && doc.attr_by_name(n, "multiple").is_some() {
            for o in options(doc, n) {
                if doc.attr(o, a::SELECTED).is_some() && !is_disabled(doc, o) {
                    out.push(Entry::text(name.clone(), option_value(doc, o)));
                }
            }
            continue;
        }
        if html(doc, n) == Some(a::SELECT) && chosen(doc, n).is_none_or(|o| is_disabled(doc, o)) {
            continue;
        }
        out.push(Entry::text(name, value(doc, n).replace("\r\n", "\n").replace('\n', "\r\n")));
    }
    out
}

/// `application/x-www-form-urlencoded`.
fn urlencoded(entries: &[Entry], encoding: &'static Encoding) -> String {
    let part = |text: &str| {
        let mut out = String::with_capacity(text.len());
        for &b in encode(text, encoding, |c| format!("&#{};", c as u32)).iter() {
            match b {
                b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => out.push(b as char),
                b' ' => out.push('+'),
                _ => out.push_str(&format!("%{b:02X}")),
            }
        }
        out
    };
    let pairs: Vec<String> = entries.iter().map(|e| format!("{}={}", part(&e.name), part(&e.value))).collect();
    pairs.join("&")
}

/// `multipart/form-data`. Files that the user has chosen are only named here.
fn multipart(entries: &[Entry], encoding: &'static Encoding) -> FormBody {
    let bytes = |text: &str| encode(text, encoding, |c| format!("&#{};", c as u32)).into_owned();
    // Whatever begins a line in what is sent, the random part does not.
    let boundary = format!("----LeaniumForm{}", super::random_name());
    let quote = |text: &str| bytes(&text.replace('\r', "%0D").replace('\n', "%0A").replace('"', "%22"));
    let (mut out, mut files) = (Vec::new(), Vec::new());
    for Entry { name, value, file } in entries {
        out.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"").as_bytes());
        out.extend(quote(name));
        if let Some(file) = file {
            // Script may have named the type.
            let mime = file.as_ref().map(|f| f.mime.as_str()).filter(|m| !m.is_empty() && m.bytes().all(|b| (b' '..=b'~').contains(&b)));
            let mime = mime.unwrap_or("application/octet-stream");
            out.extend_from_slice(b"\"; filename=\"");
            out.extend(quote(value));
            out.extend_from_slice(format!("\"\r\nContent-Type: {mime}\r\n\r\n").as_bytes());
            match file.as_ref().map(|f| &f.content) {
                Some(Content::Picked(file)) => files.push((out.len(), file.clone())),
                Some(Content::Made(file)) => out.extend_from_slice(&file.bytes),
                None => {}
            }
        } else {
            out.extend_from_slice(b"\"\r\n\r\n");
            out.extend(bytes(value));
        }
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    FormBody { kind: format!("multipart/form-data; boundary={boundary}"), bytes: out, files }
}

/// The type of a file, by its name.
pub(super) fn known_type(name: &str) -> Option<&'static str> {
    Some(match name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).as_deref() {
        Some("avif") => "image/avif",
        Some("css") => "text/css",
        Some("csv") => "text/csv",
        Some("gif") => "image/gif",
        Some("htm" | "html") => "text/html",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("json") => "application/json",
        Some("mp3") => "audio/mpeg",
        Some("mp4") => "video/mp4",
        Some("pdf") => "application/pdf",
        Some("png") => "image/png",
        Some("svg") => "image/svg+xml",
        Some("txt") => "text/plain",
        Some("webm") => "video/webm",
        Some("webp") => "image/webp",
        Some("xml") => "text/xml",
        Some("zip") => "application/zip",
        _ => return None,
    })
}

/// The script that a form has for its address, and its target.
pub(crate) fn code(doc: &Document, form: NodeId, submitter: Option<NodeId>, base: &Url) -> Option<(Url, String)> {
    let of = |name: &str| {
        let own = submitter.and_then(|s| doc.attr_by_name(s, &format!("form{name}")));
        own.or_else(|| doc.attr_by_name(form, name))
    };
    let url = super::code_in(base, of("action")?)?;
    let is_dialog = of("method").is_some_and(|m| m.eq_ignore_ascii_case("dialog"));
    (!is_dialog).then(|| (url, of("target").unwrap_or("").to_owned()))
}

/// Where a form goes and what it sends there. `None` if it stays, as with
/// `method=dialog` or an address that forms must not use. `encoding` is that of
/// the document.
pub(crate) fn submission(
    doc: &Document,
    form: NodeId,
    submitter: Option<NodeId>,
    page: &Url,
    base: &Url,
    encoding: &'static Encoding,
    files: &Chosen,
) -> Option<Submission> {
    submission_with_entries(doc, form, submitter, page, base, encoding, files, None)
}

pub(super) fn posts(doc: &Document, form: NodeId, submitter: Option<NodeId>) -> bool {
    submitter.and_then(|s| doc.attr_by_name(s, "formmethod"))
        .or_else(|| doc.attr_by_name(form, "method"))
        .is_some_and(|m| crate::urls::bare(m).trim().eq_ignore_ascii_case("post"))
}

/// Keys and values are escaped, so only a file marker can end in a colon.
/// Reject incomplete lists rather than sending fields from the original form.
pub(super) fn edited_entries(pairs: &str, files: &[Held]) -> Option<Vec<Entry>> {
    let field = |s: &str| super::decode(s, false).replace("\r\n", "\n").replace('\r', "\n").replace('\n', "\r\n");
    let mut files = files.iter();
    let mut entries = Vec::new();
    if !pairs.is_empty() {
        for pair in pairs.split('&') {
            if let Some(key) = pair.strip_suffix(':') {
                entries.push(Entry::upload(field(key), files.next()?));
            } else {
                let (key, value) = pair.split_once('=')?;
                entries.push(Entry::text(field(key), field(value)));
            }
        }
    }
    files.next().is_none().then_some(entries)
}

pub(super) fn form_encoding(doc: &Document, form: NodeId, encoding: &'static Encoding) -> &'static Encoding {
    // What it names itself comes first. In UTF-16 nothing is sent.
    let named = doc.attr_by_name(form, "accept-charset").unwrap_or("");
    let named = named.split([' ', ',', '\t', '\n']).find_map(|l| Encoding::for_label(l.as_bytes()));
    named.unwrap_or(encoding).output_encoding()
}

pub(super) fn submission_with_entries(
    doc: &Document,
    form: NodeId,
    submitter: Option<NodeId>,
    page: &Url,
    base: &Url,
    encoding: &'static Encoding,
    files: &Chosen,
    edited: Option<(Vec<Entry>, &'static Encoding)>,
) -> Option<Submission> {
    let own = |name: &str| submitter.and_then(|s| doc.attr_by_name(s, &format!("form{name}")));
    let address = |name: &str| own(name).or_else(|| doc.attr_by_name(form, name)).map(crate::urls::bare);
    let of = |name: &str| address(name).map(str::trim);
    let action = address("action").filter(|s| !s.is_empty());
    let mut url = match action {
        Some(to) => super::resolve_link_in(page, base, to, encoding)?,
        None => page.clone(),
    };
    url.set_fragment(None);
    let window = of("target").unwrap_or("").to_owned();
    let (entries, encoding) = edited.unwrap_or_else(|| {
        let encoding = form_encoding(doc, form, encoding);
        (entries(doc, form, submitter, files, encoding), encoding)
    });
    let method = of("method").unwrap_or("get").to_ascii_lowercase();
    match method.as_str() {
        "dialog" => None,
        "post" if matches!(url.scheme(), "http" | "https") => {
            let body = match of("enctype").unwrap_or("").to_ascii_lowercase().as_str() {
                "multipart/form-data" => multipart(&entries, encoding),
                "text/plain" => {
                    let text: String = entries.iter().map(|e| format!("{}={}\r\n", e.name, e.value)).collect();
                    let bytes = encode(&text, encoding, |c| format!("&#{};", c as u32)).into_owned();
                    FormBody { kind: "text/plain".into(), bytes, files: Vec::new() }
                }
                _ => FormBody {
                    kind: "application/x-www-form-urlencoded".into(),
                    bytes: urlencoded(&entries, encoding).into_bytes(),
                    files: Vec::new(),
                },
            };
            Some(Submission { url, body: Some(body), window })
        }
        _ => {
            if matches!(url.scheme(), "http" | "https" | "file") {
                url.set_query(Some(&urlencoded(&entries, encoding)));
            }
            Some(Submission { url, body: None, window })
        }
    }
}

/// Whether an element takes the focus, by a click or by the keyboard.
pub(crate) fn is_focusable(doc: &Document, node: NodeId) -> bool {
    if is_disabled(doc, node) {
        return false;
    }
    if doc.attr_by_name(node, "tabindex").is_some_and(|t| t.trim().parse::<i32>().is_ok()) {
        return true;
    }
    match html(doc, node) {
        Some(a::BUTTON | a::SELECT | a::TEXTAREA | a::IFRAME) => true,
        Some(a::INPUT) => input_type(doc, node).is_some_and(|t| t != "hidden"),
        Some(a::A | a::AREA) => doc.attr(node, a::HREF).is_some(),
        Some(_) => doc.tag_name(node).is_some_and(|t| t == "summary") || is_editable(doc, node),
        None => false,
    }
}

/// What `tabindex` says.
pub(crate) fn given_tab_index(doc: &Document, node: NodeId) -> Option<i32> {
    doc.attr_by_name(node, "tabindex")?.trim().parse().ok()
}

/// What takes the focus if the pointer presses `node`: the innermost element
/// around it that does, or what a host lets have it (`delegatesFocus`). `now`
/// has it, and keeps it if it is in such a host.
pub(crate) fn focus_at(doc: &Document, node: NodeId, now: Option<NodeId>, shown: &dyn Fn(NodeId) -> bool) -> Option<NodeId> {
    std::iter::once(node).chain(around(doc, node)).filter(|&n| doc.is_element(n)).find_map(|n| {
        let Some(root) = delegating(doc, n) else { return (is_focusable(doc, n) && shown(n)).then_some(n) };
        if let Some(now) = now.filter(|&now| above(doc, now).any(|a| a == root)) {
            return Some(now);
        }
        let mut can = below(doc, root).filter(|&n| doc.is_element(n) && delegating(doc, n).is_none() && is_focusable(doc, n) && shown(n));
        let wants = |&n: &NodeId| doc.attr_by_name(n, "autofocus").is_some();
        let first = can.next()?;
        Some(if wants(&first) { first } else { can.find(wants).unwrap_or(first) })
    })
}

/// The shadow root of a host that gives the focus away.
fn delegating(doc: &Document, node: NodeId) -> Option<NodeId> {
    doc.shadow_root(node).filter(|&r| doc.shadow_root_info(r).is_some_and(|i| i.init.delegates_focus))
}

/// The position of an element in the order of the Tab key, `None` if the key
/// skips it. Positive values come first.
pub(crate) fn tab_index(doc: &Document, node: NodeId) -> Option<i32> {
    if is_disabled(doc, node) {
        return None;
    }
    match given_tab_index(doc, node) {
        Some(n) => (n >= 0).then_some(n),
        None => is_focusable(doc, node).then_some(0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use encoding_rs::UTF_8;

    fn parse(html: &str) -> Document {
        lean_dom::parse_html(html.as_bytes(), None)
    }

    #[test]
    fn frame_body_budget_includes_the_closing_boundary() {
        let path = std::env::temp_dir().join(format!("leanium-frame-body-{}", std::process::id()));
        std::fs::write(&path, b"abc").unwrap();
        let file = PickedFile::new(path.clone());
        let body = FormBody { kind: String::new(), bytes: b"<>".to_vec(), files: vec![(1, file)] };
        assert_eq!(body.whole(5).unwrap(), b"<abc>");
        assert!(body.whole(4).is_err());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn what_a_form_sends() {
        let doc = parse(
            "<form id=f action='/find?old=1#x'><input name=q value='a b&ü'><input name=off disabled value=1>\
             <input type=checkbox name=c checked><input type=checkbox name=d>\
             <input type=radio name=r value=1><input type=radio name=r value=2 checked>\
             <select name=empty size=3><option>Skip</select><select name=s><option>One<option value=two selected>Two</select>\
             <textarea name=t>x\ny</textarea><input value=nameless>\
             <button name=b value=go id=b>Go</button><input type=submit name=other></form>\
             <input name=outside form=f value=yes>",
        );
        let form = by_id(&doc, doc.root(), "f").unwrap();
        let page = Url::parse("https://a.test/dir/page?x#y").unwrap();
        let Submission { url, body, window: tab } =
            submission(&doc, form, by_id(&doc, doc.root(), "b"), &page, &page, UTF_8, &Chosen::default()).unwrap();
        assert_eq!(
            url.as_str(),
            "https://a.test/find?q=a+b%26%C3%BC&c=on&r=2&s=two&t=x%0D%0Ay&b=go&outside=yes"
        );
        assert!(body.is_none() && tab.is_empty());
    }

    #[test]
    fn formdata_skips_disabled_selected_options() {
        let doc = parse(
            "<form id=f><select name=x multiple><option selected>keep</option>
             <option disabled selected>disabled</option><optgroup disabled><option selected>grouped</option></optgroup></select>
             <select name=y><option>fallback</option><option disabled selected>blocked</option></select>
             <select name=z><optgroup disabled><option selected>blocked</option></optgroup></select></form>",
        );
        let form = by_id(&doc, doc.root(), "f").unwrap();
        let data = entries(&doc, form, None, &Chosen::default(), UTF_8);
        assert_eq!(urlencoded(&data, UTF_8), "x=keep");
    }

    #[test]
    fn post_and_refused_targets() {
        let page = Url::parse("https://a.test/p").unwrap();
        let of = |html: &str| {
            let doc = parse(html);
            let form = by_id(&doc, doc.root(), "f").unwrap();
            submission(&doc, form, by_id(&doc, doc.root(), "b"), &page, &page, encoding_rs::EUC_JP, &Chosen::default())
        };
        let sent = |html: &str| {
            let Submission { url, body, .. } = of(html).unwrap();
            assert_eq!(url.as_str(), "https://a.test/p");
            let body = body.unwrap();
            (body.kind, String::from_utf8(body.bytes).unwrap())
        };
        let legends = "<form id=f method=POST><fieldset disabled><p></p><legend><span><input name=a value=1></span></legend>
            <legend><input name=b></legend><fieldset disabled><legend><input name=c></legend></fieldset></fieldset></form>";
        assert_eq!(sent(legends).1, "a=1");
        // In the encoding of the document, or its own.
        let url_encoded = "application/x-www-form-urlencoded".to_owned();
        assert_eq!(sent("<form id=f method=POST><input name=a value='1あ\u{1f600}'></form>"), (url_encoded.clone(), "a=1%A4%A2%26%23128512%3B".into()));
        let own = "<form id=f method=POST accept-charset='x, UTF-16 euc-kr'><input name=a value=é><input type=hidden name=_charset_></form>";
        assert_eq!(sent(own), (url_encoded, "a=%C3%A9&_charset_=UTF-8".into()));
        let (kind, body) = sent("<form id=f method=POST enctype=multipart/form-data><input name='a\"' value=1><input type=file name=b></form>");
        let boundary = kind.strip_prefix("multipart/form-data; boundary=").unwrap();
        let file = "form-data; name=\"b\"; filename=\"\"\r\nContent-Type: application/octet-stream\r\n\r\n\r\n";
        assert_eq!(body, format!("--{boundary}\r\nContent-Disposition: form-data; name=\"a%22\"\r\n\r\n1\r\n--{boundary}\r\nContent-Disposition: {file}--{boundary}--\r\n"));
        assert_eq!(sent("<form id=f method=POST enctype=text/plain><input name=a value='1 2'></form>").1, "a=1 2\r\n");
        let Submission { url, .. } = of("<form id=f><button id=b formaction=/other name=n value=v></form>").unwrap();
        assert_eq!(url.as_str(), "https://a.test/other?n=v");
        assert!(of("<form id=f action='javascript:1'></form>").is_none());
        assert!(of("<form id=f method=dialog></form>").is_none());
    }

    #[test]
    fn labels_and_focus() {
        let doc = parse(
            "<label id=l><span>x</span><input id=i></label><label id=m for=t>y</label><textarea id=t></textarea>\
             <a id=a>no link</a><a id=h href=x>link</a><div id=d tabindex=-1></div><fieldset disabled><button id=b></button></fieldset>",
        );
        let id = |i| by_id(&doc, doc.root(), i).unwrap();
        assert_eq!(label_target(&doc, id("l")), Some(id("i")));
        assert_eq!(label_target(&doc, id("m")), Some(id("t")));
        assert!(!is_focusable(&doc, id("a")) && is_focusable(&doc, id("h")));
        assert!(is_focusable(&doc, id("d")) && tab_index(&doc, id("d")).is_none());
        assert!(!is_focusable(&doc, id("b")));
    }
}
