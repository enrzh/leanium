//! The commands of `document.execCommand` by their names.

use super::flow::{name, Flow, Spot};
use super::{format, is_on, node_at, ordered, Command, Done, Editing, Format, LookKind, Step, Tree};
use crate::{Boundary, Document, NodeId};

const KNOWN: &[&str] = &[
    "backcolor", "bold", "copy", "createlink", "cut", "defaultparagraphseparator", "delete", "fontname", "fontsize",
    "forecolor", "formatblock", "forwarddelete", "hilitecolor", "indent", "inserthorizontalrule", "inserthtml",
    "insertimage", "insertlinebreak", "insertorderedlist", "insertparagraph", "inserttext", "insertunorderedlist",
    "italic", "justifycenter", "justifyfull", "justifyleft", "justifyright", "outdent", "redo", "removeformat",
    "selectall", "strikethrough", "stylewithcss", "subscript", "superscript", "underline", "undo", "unlink",
];

/// Whether there is such a command, whatever its case.
pub fn is_known(name: &str) -> bool {
    KNOWN.binary_search(&name.to_ascii_lowercase().as_str()).is_ok()
}

pub(super) fn toggle(name: &str) -> Option<LookKind> {
    Some(match name {
        "bold" => LookKind::Bold,
        "italic" => LookKind::Italic,
        "underline" => LookKind::Underline,
        "strikethrough" => LookKind::Strike,
        "subscript" => LookKind::Sub,
        "superscript" => LookKind::Super,
        _ => return None,
    })
}

fn side(name: &str) -> Option<&'static str> {
    Some(match name {
        "justifyleft" => "left",
        "justifycenter" => "center",
        "justifyright" => "right",
        "justifyfull" => "justify",
        _ => return None,
    })
}

fn escaped(value: &str) -> String {
    let mut out = String::new();
    super::clean::escape(value, &mut out);
    out
}

/// What a command of script is, and which `inputType` it has. `None` for those that are no
/// change, that do not exist, or whose value makes no sense.
fn command(name: &str, value: &str) -> Option<(Command, &'static str)> {
    let some = |v: &str| (!v.is_empty()).then(|| v.to_owned());
    let format = |f: Format, kind| Some((Command::Format(f), kind));
    match name {
        "bold" => format(Format::Toggle("bold"), "formatBold"),
        "italic" => format(Format::Toggle("italic"), "formatItalic"),
        "underline" => format(Format::Toggle("underline"), "formatUnderline"),
        "strikethrough" => format(Format::Toggle("strikethrough"), "formatStrikeThrough"),
        "subscript" => format(Format::Toggle("subscript"), "formatSubscript"),
        "superscript" => format(Format::Toggle("superscript"), "formatSuperscript"),
        "forecolor" => format(Format::Color(some(value)?), "formatFontColor"),
        "hilitecolor" | "backcolor" => format(Format::Back(some(value)?), "formatBackColor"),
        "fontname" => format(Format::Font(some(value)?), "formatFontName"),
        "fontsize" => {
            let size = value.trim().parse::<i32>().ok()?.clamp(1, 7);
            format(Format::Size(size.to_string()), "")
        }
        "createlink" => format(Format::Link(some(value)?), "insertLink"),
        "unlink" => format(Format::Unlink, ""),
        "removeformat" => format(Format::Clear, "formatRemove"),
        "formatblock" => {
            let tag = value.trim().trim_start_matches('<').trim_end_matches('>').to_ascii_lowercase();
            let known = matches!(tag.as_str(), "p" | "div" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "pre" | "address" | "blockquote");
            known.then_some((Command::Format(Format::Block(tag)), ""))
        }
        "insertorderedlist" => format(Format::List("ol"), "insertOrderedList"),
        "insertunorderedlist" => format(Format::List("ul"), "insertUnorderedList"),
        "indent" => format(Format::Indent, "formatIndent"),
        "outdent" => format(Format::Outdent, "formatOutdent"),
        "justifyleft" => format(Format::Justify("left"), "formatJustifyLeft"),
        "justifycenter" => format(Format::Justify("center"), "formatJustifyCenter"),
        "justifyright" => format(Format::Justify("right"), "formatJustifyRight"),
        "justifyfull" => format(Format::Justify("justify"), "formatJustifyFull"),
        "inserttext" => Some((Command::Text(value.to_owned()), "insertText")),
        "inserthtml" => Some((Command::Html(value.to_owned()), "")),
        "insertimage" => Some((Command::Html(format!("<img src=\"{}\">", escaped(&some(value)?))), "")),
        "inserthorizontalrule" => Some((Command::Html("<hr>".to_owned()), "insertHorizontalRule")),
        "insertparagraph" => Some((Command::Paragraph, "insertParagraph")),
        "insertlinebreak" => Some((Command::Break, "insertLineBreak")),
        "delete" => Some((Command::Delete { step: Step::Char, back: true }, "deleteContentBackward")),
        "forwarddelete" => Some((Command::Delete { step: Step::Char, back: false }, "deleteContentForward")),
        _ => None,
    }
}

impl Editing {
    /// `execCommand` with a name in any case, but for `copy`, `cut`, `paste` and `selectAll`.
    /// Also returns the `inputType` for its event. `None` if it did nothing.
    pub fn exec<T: Tree>(
        &mut self,
        tree: &mut T,
        at: (Boundary, Boundary),
        name: &str,
        value: &str,
        keeps: bool,
    ) -> Option<(Done, &'static str)> {
        let name = name.to_ascii_lowercase();
        let still = Done { selected: at, changed: false };
        match name.as_str() {
            "stylewithcss" => {
                self.css = !value.eq_ignore_ascii_case("false");
                return Some((still, ""));
            }
            "defaultparagraphseparator" => {
                match value.to_ascii_lowercase().as_str() {
                    "p" => self.paragraphs = true,
                    "div" => self.paragraphs = false,
                    _ => return None,
                }
                return Some((still, ""));
            }
            "undo" | "redo" => {
                let redo = name == "redo";
                let host = ordered(tree.doc(), at, self.design)?.0;
                return Some((self.undo(tree, host.node, redo)?, if redo { "historyRedo" } else { "historyUndo" }));
            }
            _ => {}
        }
        let (command, kind) = command(&name, value)?;
        Some((self.run(tree, at, &command, keeps)?, kind))
    }

    /// `queryCommandEnabled`. `copy` and `cut` need something selected.
    pub fn is_enabled(&self, doc: &Document, at: Option<(Boundary, Boundary)>, name: &str) -> bool {
        let name = name.to_ascii_lowercase();
        if !is_known(&name) {
            return false;
        }
        let Some(at) = at else { return name == "selectall" };
        if name == "selectall" {
            return true;
        }
        if name == "copy" {
            return at.0 != at.1;
        }
        let Some((host, ..)) = ordered(doc, at, self.design) else { return false };
        match name.as_str() {
            "undo" => self.can_undo(host.node, false),
            "redo" => self.can_undo(host.node, true),
            "cut" => at.0 != at.1,
            "createlink" => !host.plain && at.0 != at.1,
            // They do not take just any value.
            "fontsize" | "formatblock" => !host.plain,
            _ => !host.plain || !matches!(command(&name, "x"), Some((Command::Format(_), _))),
        }
    }

    /// `queryCommandState`
    pub fn state(&self, doc: &Document, at: (Boundary, Boundary), name: &str, keeps: bool) -> bool {
        let name = name.to_ascii_lowercase();
        if name == "stylewithcss" {
            return self.css;
        }
        let Some((flow, start, end)) = self.look(doc, at, keeps) else { return false };
        if let Some(kind) = toggle(&name) {
            let here = self.pending.as_ref().filter(|p| at.0 == at.1 && p.0 == at.0);
            return is_on(&flow, kind, start, end, here.map(|p| p.1.as_slice()));
        }
        if let Some(side) = side(&name) {
            return aligned(&flow, start) == Some(side) || side == "left" && aligned(&flow, start).is_none();
        }
        let list = match name.as_str() {
            "insertorderedlist" => "ol",
            "insertunorderedlist" => "ul",
            _ => return false,
        };
        let nearest = around(&flow, start).find(|&n| super::flow::is_list(super::flow::name(doc, n)));
        nearest.is_some_and(|n| super::flow::name(doc, n) == list)
    }

    /// `queryCommandValue`, as far as elements say. `Err` has the element whose computed
    /// style has the rest, and the property.
    pub fn value(
        &self,
        doc: &Document,
        at: (Boundary, Boundary),
        command: &str,
        keeps: bool,
    ) -> Result<String, Option<(NodeId, &'static str)>> {
        let command = command.to_ascii_lowercase();
        if command == "defaultparagraphseparator" {
            return Ok(if self.paragraphs { "p" } else { "div" }.to_owned());
        }
        let Some((flow, start, end)) = self.look(doc, at, keeps) else { return Err(None) };
        if toggle(&command).is_some() || side(&command).is_some() || command.ends_with("list") {
            return Ok(self.state(doc, at, &command, keeps).to_string());
        }
        let (kind, property) = match command.as_str() {
            "forecolor" => (LookKind::Color, "color"),
            "hilitecolor" | "backcolor" => (LookKind::Back, "background-color"),
            "fontname" => (LookKind::Font, "font-family"),
            "fontsize" => (LookKind::Size, "font-size"),
            "formatblock" => {
                let block = around(&flow, start).map(|n| name(doc, n)).find(|n| {
                    matches!(*n, "p" | "div" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "pre" | "address" | "blockquote")
                });
                return Ok(block.unwrap_or("").to_owned());
            }
            _ => return Err(None),
        };
        if let Some((_, looks)) = self.pending.as_ref().filter(|p| at.0 == at.1 && p.0 == at.0) {
            if let Some(value) = looks.iter().find(|l| l.kind == kind).and_then(|l| l.value.clone()) {
                return Ok(value);
            }
        }
        let first = if start == end { flow.hug(start) } else { flow.hug_ahead(start) };
        let node = node_at(first);
        if kind == LookKind::Size {
            return Ok(format::look_at(&flow, node, kind).unwrap_or_else(|| "3".to_owned()));
        }
        let element = if doc.is_element(node) { Some(node) } else { doc.parent(node) };
        Err(element.map(|n| (n, property)))
    }

    fn look<'d>(&self, doc: &'d Document, at: (Boundary, Boundary), keeps: bool) -> Option<(Flow<'d>, Spot, Spot)> {
        let (host, first, last) = ordered(doc, at, self.design)?;
        let flow = Flow { doc, host: host.node, keeps };
        Some((flow, flow.spot(first)?, flow.spot(last)?))
    }
}

/// The elements around a place in its host.
fn around<'d>(flow: &Flow<'d>, at: Spot) -> impl Iterator<Item = NodeId> + 'd {
    let (doc, host, node) = (flow.doc, flow.host, node_at(at));
    std::iter::once(node).chain(doc.ancestors(node)).take_while(move |&n| n != host).filter(move |&n| doc.is_element(n))
}

fn aligned<'d>(flow: &Flow<'d>, at: Spot) -> Option<&'d str> {
    let doc = flow.doc;
    around(flow, at).find_map(|n| format::style_of(doc, n, "text-align").or_else(|| doc.attr_by_name(n, "align")))
}
